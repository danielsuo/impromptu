// Dev-only gallery fixture for <imp-shell> (excluded from prod asset_manifest.json).
import { type ImpPane, definePane } from '../../components/pane';
import { type ImpShell, defineShell } from '../../components/shell';
import { type ImpSplit, defineSplit } from '../../components/split';
import { type ImpStatusbar, defineStatusbar } from '../../components/statusbar';
import { type ImpToolbar, defineToolbar } from '../../components/toolbar';
import type { ComponentFixture } from './plot.fixture';

function mkBtn(text: string): HTMLButtonElement {
  const b = document.createElement('button');
  b.type = 'button';
  b.textContent = text;
  return b;
}

export const shellFixture: ComponentFixture = {
  id: 'shell',
  tag: 'imp-shell',
  title: 'Shell',
  cohort: 'V0',
  scenarios: [
    {
      id: 'chromeless-stream',
      label: 'Chromeless single-stream (passive top status + bottom action bar)',
      render(host) {
        defineShell(); defineStatusbar(); defineToolbar();
        const shell = document.createElement('imp-shell') as ImpShell;
        shell.style.blockSize = '360px';
        const top = document.createElement('imp-statusbar') as ImpStatusbar;
        top.dataset['slot'] = 'topbar';
        top.compact = true;
        top.items = [{ id: 'sync', ariaLabel: 'Connected', tone: 'ok', slot: 'end' }];
        const main = document.createElement('main');
        main.dataset['slot'] = 'main';
        main.append(mkBtn('Primary stream action'));
        const bot = document.createElement('imp-toolbar') as ImpToolbar;
        bot.dataset['slot'] = 'bottombar';
        bot.distribute = 'even';
        bot.label = 'Quick actions';
        bot.dataset['hideOnKb'] = '';
        for (const name of ['Home', 'Search', 'Compose', 'More']) bot.appendChild(mkBtn(name));
        shell.append(top, main, bot);
        host.appendChild(shell);
        return shell;
      },
    },
    {
      id: 'workbench-with-floats',
      label: 'Multi-pane workbench with anchored dock & free-floating PiP',
      render(host) {
        defineShell(); defineSplit(); definePane(); defineStatusbar();
        const shell = document.createElement('imp-shell') as ImpShell;
        shell.style.blockSize = '420px';
        const split = document.createElement('imp-split') as ImpSplit;
        split.dataset['slot'] = 'main';
        split.sizes = [0.6, 0.4];
        split.minPx = [180, 140];
        for (const lbl of ['Editor', 'Preview']) {
          const p = document.createElement('imp-pane') as ImpPane;
          p.label = lbl;
          p.appendChild(mkBtn(`${lbl} focus`));
          split.appendChild(p);
        }
        const dock = document.createElement('imp-pane') as ImpPane;
        dock.dataset['slot'] = 'float';
        dock.anchor = 'bottom-center';
        dock.offset = [0, 8];
        dock.label = 'Command dock';
        dock.appendChild(mkBtn('Run'));
        const pip = document.createElement('imp-pane') as ImpPane;
        pip.dataset['slot'] = 'float';
        pip.pin = 'float';
        pip.label = 'Inspector';
        pip.width = 220;
        pip.height = 120;
        pip.offset = [16, 16];
        const status = document.createElement('imp-statusbar') as ImpStatusbar;
        status.dataset['slot'] = 'bottombar';
        status.items = [
          { id: 'state', label: 'Ready', tone: 'ok', slot: 'start' },
          { id: 'pos', label: 'Ln 12, Col 4', slot: 'end', priority: 2 },
        ];
        shell.append(split, dock, pip, status);
        host.appendChild(shell);
        return shell;
      },
    },
  ],
};

export default shellFixture;
