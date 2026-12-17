/**
 * `@imp` Feedback Feature Slice (`plugins/feedback/assets/`) — pure ES2022 module.
 * Owns developer-mode bug feedback modal/inline host (`feedback_host.ts`) and
 * draggable FAB (`feedback_fab.ts`) behind a typed `FeedbackHostAdapter`.
 */
import {
  registerFeedbackFabWidget,
  setFeedbackFabHost,
  type FeedbackFabHostBridge,
} from './feedback_fab';
import { createFeedbackHost } from './feedback_host';
import type { FeedbackFeatureHandle, FeedbackHostAdapter } from './types';

export {
  ImpFeedbackFab,
  createBugIconSvg,
  createFeedbackFab,
  ensureFeedbackFabStyles,
  registerFeedbackFabWidget,
  setFeedbackFabHost,
  type FeedbackFabHostBridge,
} from './feedback_fab';
export {
  DEV_MODE_EVENT,
  FEEDBACK_OPEN_EVENT,
  createFeedbackHost,
} from './feedback_host';
export { mountFeedbackTriage } from './feedback_triage';
export { ensureFeedbackHostStyles } from './styles';
export type {
  FeedbackFeatureHandle,
  FeedbackHostAdapter,
  FeedbackRuntimeApi,
} from './types';

/** Initializes and registers the feedback modal host and draggable FAB widgets. */
export function registerFeedbackFeature(
  host: FeedbackHostAdapter,
): FeedbackFeatureHandle {
  const handle = createFeedbackHost(host);
  const fabBridge: FeedbackFabHostBridge = {
    isDevMode: handle.isDevMode,
    isOpen: handle.isOpen,
    open: () => handle.open(),
    registerWidget: (desc) => host.registerWidget(desc),
  };
  setFeedbackFabHost(fabBridge);
  registerFeedbackFabWidget(fabBridge);
  return handle;
}
