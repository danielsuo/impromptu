/**
 * Backward-compat shim for app-specific feedback FAB (canonical: `plugins/feedback/assets/feedback_fab.ts`).
 * Kept for `/components/feedback_fab.js` and `/components.js` until Wave 2C deletes legacy shims.
 */
import { registerFeedbackFabWidget as registerFeatureFeedbackFabWidget } from '../../plugins/feedback/assets/feedback_fab';

export {
  ImpFeedbackFab,
  createBugIconSvg,
  createFeedbackFab,
  ensureFeedbackFabStyles,
  setFeedbackFabHost,
} from '../../plugins/feedback/assets/feedback_fab';
export const FEEDBACK_FAB_WIDGET_KIND = 'feedback-fab';

/** Registers the `feedback-fab` widget using the canonical `plugins/feedback/assets/` implementation. */
export function registerFeedbackFabWidget(): void {
  if (typeof window === 'undefined') return;
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  if (W['feedback-fab']) return;
  registerFeatureFeedbackFabWidget({
    isDevMode: () => (window.IMP_FEEDBACK?.isDevMode ? window.IMP_FEEDBACK.isDevMode() : true),
    isOpen: () => (window.IMP_FEEDBACK?.isOpen ? window.IMP_FEEDBACK.isOpen() : false),
    open: () => window.IMP_FEEDBACK?.open?.(),
    registerWidget: (desc) => {
      W[desc.kind] = desc.render as unknown as TmuxWidgetFn;
    },
  });
}

registerFeedbackFabWidget();
