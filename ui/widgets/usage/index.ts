export {renderGuardrailView} from './guardrail_view';
export {
  pickTelemetryWindow,
  renderSlotTelemetrySection,
} from './slot_telemetry_section';
export {
  isSlotPool,
  renderSlotPoolView,
  selectSlotPoolsAndGuardrails,
  selectSlotPools,
} from './slot_pool_view';
export {renderPoolViews} from './pool_views';
export {resolveQuotaRegime} from '@imp/components';
export {
  computeFrequency24h,
  computeGuardrailDimPoint,
  computeGuardrailSummary,
  sanitizeStatusDetail,
} from './regime';
export {ensureUsageQuotaStyles} from './styles';
export type * from './types';
export {
  mountUsageQuotaExplorer,
  normalizeQuotaHistoryPayload,
  readStateFromSearch,
  UsageQuotaExplorerWidget,
  writeStateToUrl,
} from './usage_explorer';

import type {UsageQuotaHostAdapter} from './types';
import {UsageQuotaExplorerWidget} from './usage_explorer';

export interface UsageQuotaFeatureHandle {
  renderUsageQuota: (body: HTMLElement) => void;
  unmountUsageQuota: (body: HTMLElement) => void;
}

export function registerUsageQuotaFeature(
  host: UsageQuotaHostAdapter,
): UsageQuotaFeatureHandle {
  const mounted = new WeakMap<HTMLElement, UsageQuotaExplorerWidget>();
  return {
    renderUsageQuota(body: HTMLElement): void {
      const existing = mounted.get(body);
      if (existing && body.querySelector('[data-widget="usage-quota"]')) {
        existing.notifyShown();
        return;
      }
      if (existing) {
        existing.destroy();
        mounted.delete(body);
      }
      const widget = new UsageQuotaExplorerWidget(body, host);
      widget.mount();
      mounted.set(body, widget);
    },
    unmountUsageQuota(body: HTMLElement): void {
      const existing = mounted.get(body);
      if (existing) {
        existing.destroy();
        mounted.delete(body);
      }
    },
  };
}
