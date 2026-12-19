// Dev-only gallery fixture for <imp-progress> (excluded from prod asset_manifest.json).
import { type ImpProgress, type ProgressTone, defineProgress } from '../../components/progress';
import type { ComponentFixture } from './plot.fixture';

function makeProgress(opts: {
  label: string;
  value?: number | null;
  max?: number;
  tone?: ProgressTone;
  disabled?: boolean;
}): ImpProgress {
  defineProgress();
  const el = document.createElement('imp-progress') as ImpProgress;
  el.label = opts.label;
  if (opts.max !== undefined) el.max = opts.max;
  if (opts.tone) el.tone = opts.tone;
  if (opts.disabled) el.disabled = true;
  el.value = opts.value ?? null;
  return el;
}

export const progressFixture: ComponentFixture = {
  id: 'progress',
  tag: 'imp-progress',
  title: 'Progress',
  cohort: 'V0',
  scenarios: [
    {
      id: 'determinate-and-indeterminate',
      label: 'Determinate tones, completion, indeterminate, and disabled',
      render(host) {
        const col = document.createElement('div');
        col.style.display = 'grid';
        col.style.gap = 'var(--imp-space-3)';
        col.append(
          makeProgress({ label: 'Uploading bundle', value: 38, tone: 'accent' }),
          makeProgress({ label: 'Verification passed', value: 100, tone: 'ok' }),
          makeProgress({ label: 'Retrying shard', value: 62, tone: 'warn' }),
          makeProgress({ label: 'Failed step', value: 24, tone: 'danger' }),
          makeProgress({ label: 'Indexing', value: 3, max: 8, tone: 'info' }),
          makeProgress({ label: 'Syncing stream', value: null }),
          makeProgress({ label: 'Paused transfer', value: 50, disabled: true }),
        );
        host.appendChild(col);
        return col;
      },
    },
  ],
};

export default progressFixture;
