// Dev-only gallery fixture for <imp-grid> (excluded from prod asset_manifest.json).
import { type ImpGrid, defineGrid } from '../../components/grid';
import type { ComponentFixture } from './plot.fixture';

function cell(text: string, colSpan?: number, rowSpan?: number): HTMLDivElement {
  const d = document.createElement('div');
  d.textContent = text;
  if (colSpan) d.dataset['colSpan'] = String(colSpan);
  if (rowSpan) d.dataset['rowSpan'] = String(rowSpan);
  return d;
}

export const gridFixture: ComponentFixture = {
  id: 'grid',
  tag: 'imp-grid',
  title: 'Grid',
  cohort: 'V0',
  scenarios: [
    {
      id: 'auto-fit-spans',
      label: 'Auto-fit responsive grid with clamped data-col-span',
      render(host) {
        defineGrid();
        const grid = document.createElement('imp-grid') as ImpGrid;
        grid.minColWidth = '180px';
        grid.gap = '3';
        grid.append(cell('Hero (span 4)', 4), cell('Metric A'), cell('Metric B'), cell('Wide (span 2)', 2, 2), cell('Metric C'));
        host.appendChild(grid);
        return grid;
      },
    },
    {
      id: 'fixed-columns',
      label: 'Fixed 3-column grid',
      render(host) {
        defineGrid();
        const grid = document.createElement('imp-grid') as ImpGrid;
        grid.columns = 3;
        grid.gap = '2';
        for (let i = 1; i <= 6; i++) grid.appendChild(cell(`Tile ${i}`));
        host.appendChild(grid);
        return grid;
      },
    },
  ],
};

export default gridFixture;
