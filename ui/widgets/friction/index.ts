/**
 * `@imp` Proactive Learning & Friction Diagnosis Feature Slice (`ui/widgets/friction/`) —
 * pure ES2022 module owning the collapsible insights drawer and dockable
 * `friction-insights` widget backed by `GET /api/friction`, `POST /api/friction/dismiss`,
 * and `POST /api/friction/crystallize`.
 */

import {createFrictionController} from './friction_pane';
import type {FrictionHostAdapter, FrictionPaneApi} from './types';

export {createFrictionController} from './friction_pane';
export {ensureFrictionPaneStyles} from './styles';
export type {
  ContextualTip,
  FrictionApiResponse,
  FrictionDiagnosisReport,
  FrictionHostAdapter,
  FrictionPaneApi,
  FrictionSignal,
  LearningSuggestion,
} from './types';

/** Registers the dockable `friction-insights` widget and returns the `FrictionPaneApi` controller. */
export function registerFrictionFeature(
  host: FrictionHostAdapter,
): FrictionPaneApi {
  const {api, mountInto} = createFrictionController(host);

  host.registerWidget({
    kind: 'friction-insights',
    title: 'Learning & Friction',
    splitMenu: true,
    preserveDom: true,
    render: (body) => {
      if (body.dataset.frictionMounted === '1') {
        void api.refresh();
        return;
      }
      body.dataset.frictionMounted = '1';
      mountInto(body, 'inline');
      void api.refresh();
    },
  });

  return api;
}
