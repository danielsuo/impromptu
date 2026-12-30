// Dev-only gallery fixture for <imp-sparkline> (excluded from prod asset_manifest.json).
import {
  type ImpSparkline, type SparklineBaseline, type SparklineKind, type SparklineTone, type SparklineValues, defineSparkline,
} from '../../components/sparkline';
import type { ComponentFixture } from './plot.fixture';

function makeSparkline(opts: {
  values: SparklineValues;
  kind?: SparklineKind;
  baseline?: SparklineBaseline;
  tone?: SparklineTone;
  threshold?: number;
  label: string;
}): ImpSparkline {
  defineSparkline();
  const el = document.createElement('imp-sparkline') as ImpSparkline;
  el.label = opts.label;
  if (opts.kind) el.kind = opts.kind;
  if (opts.baseline) el.baseline = opts.baseline;
  if (opts.tone) el.tone = opts.tone;
  if (opts.threshold !== undefined) el.threshold = opts.threshold;
  el.values = opts.values;
  return el;
}

const SAMPLE = [14, 19, 17, 25, 22, 31, 28, 36];

export const sparklineFixture: ComponentFixture = {
  id: 'sparkline',
  tag: 'imp-sparkline',
  title: 'Sparkline',
  cohort: 'V0',
  scenarios: [
    {
      id: 'kinds-and-tones',
      label: 'Line, area, and bar across semantic tones',
      render(host) {
        const row = document.createElement('div');
        row.style.display = 'flex';
        row.style.flexWrap = 'wrap';
        row.style.gap = 'var(--imp-space-3)';
        row.append(
          makeSparkline({ label: 'Line accent', values: SAMPLE, kind: 'line', tone: 'accent', threshold: 26 }),
          makeSparkline({ label: 'Area ok', values: SAMPLE, kind: 'area', baseline: 'zero', tone: 'ok' }),
          makeSparkline({ label: 'Bar warn', values: [4, -2, 7, 9, -3, 6, 11], kind: 'bar', tone: 'warn' }),
          makeSparkline({ label: 'Line danger', values: [40, 34, 29, 18, 11, 7], kind: 'line', tone: 'danger', threshold: 15 }),
          makeSparkline({ label: 'Area info', values: Float32Array.from(SAMPLE), kind: 'area', tone: 'info' }),
          makeSparkline({ label: 'Neutral', values: SAMPLE, tone: 'neutral' }),
        );
        host.appendChild(row);
        return row;
      },
    },
    {
      id: 'edge-states',
      label: 'Gap, single-point, constant, empty, disabled, invalid',
      render(host) {
        const row = document.createElement('div');
        row.style.display = 'flex';
        row.style.flexWrap = 'wrap';
        row.style.gap = 'var(--imp-space-3)';
        const dis = makeSparkline({ label: 'Disabled', values: SAMPLE });
        dis.setAttribute('disabled', '');
        const inv = makeSparkline({ label: 'Invalid', values: SAMPLE });
        inv.setAttribute('aria-invalid', 'true');
        row.append(
          makeSparkline({ label: 'Gapped', values: [10, 18, null, NaN, 22, 30], kind: 'area' }),
          makeSparkline({ label: 'Single', values: [42] }),
          makeSparkline({ label: 'Flat', values: [8, 8, 8, 8] }),
          makeSparkline({ label: 'Empty', values: [] }),
          dis,
          inv,
        );
        host.appendChild(row);
        return row;
      },
    },
  ],
};

export default sparklineFixture;
