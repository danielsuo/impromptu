// Dev-only gallery fixture for <imp-statusbar> (excluded from prod asset_manifest.json).
import { type ImpStatusbar, defineStatusbar } from '../../components/statusbar';
import type { ComponentFixture } from './plot.fixture';

export const statusbarFixture: ComponentFixture = {
  id: 'statusbar',
  tag: 'imp-statusbar',
  title: 'Statusbar',
  cohort: 'V0',
  scenarios: [
    {
      id: 'priority-slots',
      label: 'Start/center/end status strip with priority shedding & polite live updates',
      render(host) {
        defineStatusbar();
        const bar = document.createElement('imp-statusbar') as ImpStatusbar;
        bar.items = [
          { id: 'conn', label: 'Online', tone: 'ok', slot: 'start', priority: 0 },
          { id: 'mode', label: 'Normal', tone: 'neutral', slot: 'start', priority: 2 },
          { id: 'alert', label: '1 warning', tone: 'warn', slot: 'center', priority: 1, live: true },
          { id: 'encoding', label: 'UTF-8', slot: 'end', priority: 3 },
          { id: 'sync', label: 'Sync', slot: 'end', priority: 0, onAction: () => {} },
        ];
        host.appendChild(bar);
        return bar;
      },
    },
    {
      id: 'compact-indicators',
      label: 'Compact passive top-end icon-only indicators',
      render(host) {
        defineStatusbar();
        const bar = document.createElement('imp-statusbar') as ImpStatusbar;
        bar.compact = true;
        bar.label = 'System indicators';
        bar.items = [
          { id: 'link', ariaLabel: 'Connection healthy', tone: 'ok', slot: 'end' },
          { id: 'info', ariaLabel: '2 background tasks', tone: 'info', slot: 'end' },
        ];
        host.appendChild(bar);
        return bar;
      },
    },
  ],
};

export default statusbarFixture;
