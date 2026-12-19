// Dev-only gallery fixture for <imp-split> (excluded from prod asset_manifest.json).
import { type ImpPane, definePane } from '../../components/pane';
import { type ImpSplit, defineSplit } from '../../components/split';
import type { ComponentFixture } from './plot.fixture';

function makePane(label: string, withInput = false): ImpPane {
  definePane();
  const pane = document.createElement('imp-pane') as ImpPane;
  pane.label = label;
  const text = document.createElement('div');
  text.textContent = label;
  pane.appendChild(text);
  if (withInput) {
    const inp = document.createElement('input');
    inp.type = 'text';
    inp.value = 'Preserved across reflow';
    inp.setAttribute('aria-label', `${label} input`);
    pane.appendChild(inp);
  }
  return pane;
}

export const splitFixture: ComponentFixture = {
  id: 'split',
  tag: 'imp-split',
  title: 'Split',
  cohort: 'V0',
  scenarios: [
    {
      id: 'three-pane-collapsible',
      label: 'Horizontal 3-pane split with collapsible rails & mobile breakpoint',
      render(host) {
        defineSplit();
        const split = document.createElement('imp-split') as ImpSplit;
        split.style.blockSize = '260px';
        split.sizes = ['200px', '1fr', '220px'];
        split.minPx = [140, 200, 140];
        split.collapsible = [true, false, true];
        split.breakpoints = [{ belowPx: 640, mode: 'drawer-trail', primary: '1' }];
        split.append(makePane('Navigation'), makePane('Document', true), makePane('Details'));
        host.appendChild(split);
        return split;
      },
    },
    {
      id: 'vertical-stack',
      label: 'Vertical 2-pane split (keyboard ArrowUp/ArrowDown + zoom)',
      render(host) {
        defineSplit();
        const split = document.createElement('imp-split') as ImpSplit;
        split.style.blockSize = '280px';
        split.orientation = 'vertical';
        split.sizes = [0.65, 0.35];
        split.minPx = [80, 64];
        split.collapsible = [false, true];
        split.append(makePane('Primary'), makePane('Output'));
        host.appendChild(split);
        return split;
      },
    },
  ],
};

export default splitFixture;
