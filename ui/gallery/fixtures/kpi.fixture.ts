// Dev-only gallery Lookbook fixture for Cohort-S #50 <imp-kpi> (excluded from prod asset_manifest.json).
import { type ImpKpi, defineKpi } from '../../components/kpi';
import { type ImpSparkline, defineSparkline } from '../../components/sparkline';
import type { ComponentFixture, FixtureHandle } from '../harness';

const TREND = [18, 22, 21, 27, 25, 31, 34, 39];

export const kpiFixture: ComponentFixture<ImpKpi> = {
  tag: 'imp-kpi',
  title: 'KPI',
  cohort: 'S',
  states: ['rest', 'disabled', 'empty'],
  render(host: HTMLElement): FixtureHandle<ImpKpi> {
    defineKpi();
    defineSparkline();
    const doc = host.ownerDocument;

    const throughput = doc.createElement('imp-kpi') as ImpKpi;
    throughput.label = 'Throughput';
    throughput.format = 'rate';
    throughput.unit = 'req/s';
    throughput.value = 1840;
    throughput.delta = 140;
    throughput.deltaLabel = 'vs 1h ago';
    throughput.polarity = 'up-good';
    const spark = doc.createElement('imp-sparkline') as ImpSparkline;
    spark.setAttribute('data-slot', 'sparkline');
    spark.label = 'Throughput trend';
    spark.tone = 'ok';
    spark.kind = 'area';
    spark.values = TREND;
    throughput.appendChild(spark);

    const latency = doc.createElement('imp-kpi') as ImpKpi;
    latency.label = 'P95 latency';
    latency.format = 'duration';
    latency.value = 18.4;
    latency.delta = -2.6;
    latency.deltaLabel = 'vs baseline';
    latency.polarity = 'up-bad';
    latency.completeness = 'partial';

    const errors = doc.createElement('imp-kpi') as ImpKpi;
    errors.label = 'Error rate';
    errors.format = 'percent';
    errors.value = 0.014;
    errors.delta = 0.004;
    errors.polarity = 'up-bad';
    errors.completeness = 'stale';

    const missing = doc.createElement('imp-kpi') as ImpKpi;
    missing.label = 'Cold-start budget';
    missing.value = null;
    missing.completeness = 'unknown';

    host.append(throughput, latency, errors, missing);
    return { element: throughput, dispose(): void { host.replaceChildren(); } };
  },
};

export default kpiFixture;
