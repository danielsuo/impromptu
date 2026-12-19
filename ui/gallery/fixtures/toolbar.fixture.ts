// Dev-only gallery fixture for <imp-toolbar> (excluded from prod asset_manifest.json).
import { type ImpToolbar, defineToolbar } from '../../components/toolbar';
import type { ComponentFixture } from './plot.fixture';

function item(label: string, priority = 0, disabled = false): HTMLButtonElement {
  const b = document.createElement('button');
  b.type = 'button';
  b.textContent = label;
  if (priority) b.dataset['priority'] = String(priority);
  b.disabled = disabled;
  return b;
}

export const toolbarFixture: ComponentFixture = {
  id: 'toolbar',
  tag: 'imp-toolbar',
  title: 'Toolbar',
  cohort: 'V0',
  scenarios: [
    {
      id: 'priority-overflow',
      label: 'Roving toolbar with priority overflow collapse',
      render(host) {
        defineToolbar();
        const tb = document.createElement('imp-toolbar') as ImpToolbar;
        tb.label = 'Document actions';
        tb.append(item('Save', 0), item('Undo', 1), item('Redo', 1, true), item('Format', 2), item('Share', 3), item('Export', 4));
        host.appendChild(tb);
        return tb;
      },
    },
    {
      id: 'mobile-action-bar',
      label: 'Even-distribution 4-action mobile bottom bar (>= 44px coarse)',
      render(host) {
        defineToolbar();
        const tb = document.createElement('imp-toolbar') as ImpToolbar;
        tb.label = 'Navigation actions';
        tb.distribute = 'even';
        tb.append(item('Inbox'), item('Browse'), item('Create'), item('Settings'));
        host.appendChild(tb);
        return tb;
      },
    },
  ],
};

export default toolbarFixture;
