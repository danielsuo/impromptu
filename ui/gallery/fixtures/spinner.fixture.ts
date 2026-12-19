// Dev-only gallery fixture for <imp-spinner> (excluded from prod asset_manifest.json).
import { type ImpSpinner, type SpinnerSize, defineSpinner } from '../../components/spinner';
import type { ComponentFixture } from './plot.fixture';

function makeSpinner(size: SpinnerSize, label: string, delay?: number): ImpSpinner {
  defineSpinner();
  const el = document.createElement('imp-spinner') as ImpSpinner;
  el.size = size;
  el.label = label;
  if (delay !== undefined) el.delay = delay;
  return el;
}

export const spinnerFixture: ComponentFixture = {
  id: 'spinner',
  tag: 'imp-spinner',
  title: 'Spinner',
  cohort: 'V0',
  scenarios: [
    {
      id: 'sizes-and-delay',
      label: 'Optical sizes (sm, md, lg) with 120ms anti-flash delay and immediate mode',
      render(host) {
        const row = document.createElement('div');
        row.style.display = 'flex';
        row.style.alignItems = 'center';
        row.style.gap = 'var(--imp-space-3)';
        const dis = makeSpinner('md', 'Disabled', 0);
        dis.setAttribute('disabled', '');
        row.append(
          makeSpinner('sm', 'Loading small', 0),
          makeSpinner('md', 'Loading medium'),
          makeSpinner('lg', 'Loading large', 0),
          dis,
        );
        host.appendChild(row);
        return row;
      },
    },
  ],
};

export default spinnerFixture;
