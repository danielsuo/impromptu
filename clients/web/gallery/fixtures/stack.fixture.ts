// Dev-only gallery fixture for <imp-stack> (excluded from prod asset_manifest.json).
import { type ImpStack, defineStack } from '../../components/stack';
import type { ComponentFixture } from './plot.fixture';

function chip(label: string): HTMLSpanElement {
  const el = document.createElement('span');
  el.textContent = label;
  return el;
}

export const stackFixture: ComponentFixture = {
  id: 'stack',
  tag: 'imp-stack',
  title: 'Stack',
  cohort: 'V0',
  scenarios: [
    {
      id: 'column-and-row',
      label: 'Column stack with nested wrapping row',
      render(host) {
        defineStack();
        const col = document.createElement('imp-stack') as ImpStack;
        col.direction = 'column';
        col.gap = '3';
        const row = document.createElement('imp-stack') as ImpStack;
        row.direction = 'row';
        row.gap = '2';
        row.align = 'center';
        row.justify = 'between';
        row.wrap = true;
        for (const t of ['Alpha', 'Beta', 'Gamma', 'Delta']) row.appendChild(chip(t));
        col.append(chip('Header item'), row, chip('Footer item'));
        host.appendChild(col);
        return col;
      },
    },
  ],
};

export default stackFixture;
