// Dev-only gallery fixture for <imp-meter> (excluded from prod asset_manifest.json).
import { type ImpMeter, type MeterTone, defineMeter } from '../../components/meter';
import type { FormatKind } from '../../core/format';
import type { ComponentFixture } from './plot.fixture';

function makeMeter(opts: {
  label: string;
  value: number;
  min?: number;
  max?: number;
  warnAt?: number;
  dangerAt?: number;
  format?: FormatKind;
  unit?: string;
  tone?: MeterTone;
  disabled?: boolean;
}): ImpMeter {
  defineMeter();
  const el = document.createElement('imp-meter') as ImpMeter;
  el.label = opts.label;
  if (opts.min !== undefined) el.min = opts.min;
  if (opts.max !== undefined) el.max = opts.max;
  if (opts.warnAt !== undefined) el.warnAt = opts.warnAt;
  if (opts.dangerAt !== undefined) el.dangerAt = opts.dangerAt;
  if (opts.format) el.format = opts.format;
  if (opts.unit) el.unit = opts.unit;
  if (opts.tone) el.tone = opts.tone;
  if (opts.disabled) el.disabled = true;
  el.value = opts.value;
  return el;
}

export const meterFixture: ComponentFixture = {
  id: 'meter',
  tag: 'imp-meter',
  title: 'Meter',
  cohort: 'V0',
  scenarios: [
    {
      id: 'thresholds',
      label: 'Normal, warning, danger, and descending headroom thresholds',
      render(host) {
        const col = document.createElement('div');
        col.style.display = 'grid';
        col.style.gap = 'var(--imp-space-3)';
        col.append(
          makeMeter({ label: 'Memory usage', value: 42, warnAt: 75, dangerAt: 90, format: 'percent' }),
          makeMeter({ label: 'Queue depth', value: 81, warnAt: 75, dangerAt: 90, format: 'percent' }),
          makeMeter({ label: 'Disk allocation', value: 96, warnAt: 75, dangerAt: 90, format: 'percent' }),
          makeMeter({ label: 'Remaining budget', value: 18, warnAt: 25, dangerAt: 10, format: 'percent' }),
          makeMeter({ label: 'Throughput', value: 1450, max: 2000, format: 'rate', unit: 'req' }),
        );
        host.appendChild(col);
        return col;
      },
    },
    {
      id: 'clamping-and-states',
      label: 'Degenerate min===max, out-of-range clamp, NaN, and disabled',
      render(host) {
        const col = document.createElement('div');
        col.style.display = 'grid';
        col.style.gap = 'var(--imp-space-3)';
        col.append(
          makeMeter({ label: 'Zero span', value: 50, min: 10, max: 10 }),
          makeMeter({ label: 'Below min', value: -20, min: 0, max: 100, format: 'percent' }),
          makeMeter({ label: 'Above max', value: 180, min: 0, max: 100, format: 'percent' }),
          makeMeter({ label: 'Unavailable', value: NaN, min: 0, max: 100, format: 'percent' }),
          makeMeter({ label: 'Disabled', value: 64, format: 'percent', disabled: true }),
        );
        host.appendChild(col);
        return col;
      },
    },
  ],
};

export default meterFixture;
