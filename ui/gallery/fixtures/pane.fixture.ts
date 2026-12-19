// Dev-only gallery fixture for <imp-pane> (excluded from prod asset_manifest.json).
import { type ImpPane, definePane } from '../../components/pane';
import { type ImpShell, defineShell } from '../../components/shell';
import type { ComponentFixture } from './plot.fixture';

export const paneFixture: ComponentFixture = {
  id: 'pane',
  tag: 'imp-pane',
  title: 'Pane',
  cohort: 'V0',
  scenarios: [
    {
      id: 'docked-quiet',
      label: 'Docked pane with hover/focus quiet grab pill',
      render(host) {
        definePane();
        const pane = document.createElement('imp-pane') as ImpPane;
        pane.label = 'Outline';
        pane.pin = 'docked';
        pane.style.blockSize = '160px';
        const body = document.createElement('p');
        body.textContent = 'Hover or focus to reveal the quiet float handle.';
        pane.appendChild(body);
        host.appendChild(pane);
        return pane;
      },
    },
    {
      id: 'floating-clamped',
      label: 'Free-floating & minimized PiP panes clamped inside safeWorkRect',
      render(host) {
        defineShell(); definePane();
        const shell = document.createElement('imp-shell') as ImpShell;
        shell.style.blockSize = '300px';
        const pip = document.createElement('imp-pane') as ImpPane;
        pip.dataset['slot'] = 'float';
        pip.pin = 'float';
        pip.label = 'Scratchpad';
        pip.width = 240;
        pip.height = 140;
        pip.offset = [24, 20];
        const note = document.createElement('div');
        note.textContent = 'Always >= 8px inside safeWorkRect.';
        pip.appendChild(note);
        const mini = document.createElement('imp-pane') as ImpPane;
        mini.dataset['slot'] = 'float';
        mini.pin = 'float';
        mini.label = 'Monitor';
        mini.width = 180;
        mini.offset = [9999, 9999];
        mini.minimized = true;
        shell.append(pip, mini);
        host.appendChild(shell);
        return shell;
      },
    },
  ],
};

export default paneFixture;
