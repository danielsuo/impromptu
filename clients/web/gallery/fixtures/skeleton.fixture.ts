// Dev-only gallery fixture for <imp-skeleton> (excluded from prod asset_manifest.json).
import { type ImpSkeleton, type SkeletonVariant, defineSkeleton } from '../../components/skeleton';
import type { ComponentFixture } from './plot.fixture';

function makeSkeleton(variant: SkeletonVariant, lines = 1, delay = 0): ImpSkeleton {
  defineSkeleton();
  const el = document.createElement('imp-skeleton') as ImpSkeleton;
  el.variant = variant;
  if (variant === 'text') el.lines = lines;
  el.delay = delay;
  return el;
}

export const skeletonFixture: ComponentFixture = {
  id: 'skeleton',
  tag: 'imp-skeleton',
  title: 'Skeleton',
  cohort: 'V0',
  scenarios: [
    {
      id: 'variants',
      label: 'Phase-synced text lines, rectangle card, and circular avatar placeholders',
      render(host) {
        const col = document.createElement('div');
        col.style.display = 'grid';
        col.style.gap = 'var(--imp-space-3)';
        col.append(
          makeSkeleton('circle', 1, 0),
          makeSkeleton('text', 3, 0),
          makeSkeleton('rect', 1, 0),
          makeSkeleton('text', 2, 120),
        );
        host.appendChild(col);
        return col;
      },
    },
  ],
};

export default skeletonFixture;
