/**
 * `@imp` Getting Started / User Onboarding Feature Slice (`ui/widgets/onboarding/`) —
 * pure ES2022 module owning the interactive 4-step checklist drawer and dockable
 * `getting-started` widget backed by `GET/POST /api/onboarding`.
 */

import {createOnboardingController} from './onboarding_pane';
import type {OnboardingHostAdapter, OnboardingPaneApi} from './types';

export {createOnboardingController} from './onboarding_pane';
export {ensureOnboardingStyles} from './styles';
export type {
  OnboardingHostAdapter,
  OnboardingPaneApi,
  OnboardingState,
  OnboardingStepId,
} from './types';

/** Registers the dockable `getting-started` widget and returns the `OnboardingPaneApi` controller. */
export function registerOnboardingFeature(
  host: OnboardingHostAdapter,
): OnboardingPaneApi {
  const {api, mountInto} = createOnboardingController(host);

  host.registerWidget({
    kind: 'getting-started',
    title: 'Getting Started',
    splitMenu: true,
    preserveDom: true,
    render: (body) => {
      if (body.dataset.onboardingMounted === '1') {
        void api.refresh();
        return;
      }
      body.dataset.onboardingMounted = '1';
      mountInto(body, 'inline');
      void api.refresh();
    },
  });

  return api;
}
