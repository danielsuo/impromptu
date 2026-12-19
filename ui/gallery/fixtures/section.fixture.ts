// Dev-only gallery fixture for <imp-section> (excluded from prod asset_manifest.json).
import { type ImpSection, defineSection } from '../../components/section';
import { type ImpStack, defineStack } from '../../components/stack';
import type { ComponentFixture } from './plot.fixture';

function makeSec(title: string, body: string, opts?: { open?: boolean; group?: string; lazy?: boolean; disabled?: boolean }): ImpSection {
  defineSection();
  const s = document.createElement('imp-section') as ImpSection;
  s.title = title;
  if (opts?.group) s.group = opts.group;
  if (opts?.disabled) s.disabled = true;
  if (opts?.lazy) {
    s.lazy = true;
    s.renderBody = () => {
      const p = document.createElement('p');
      p.textContent = body;
      return p;
    };
  } else {
    const p = document.createElement('p');
    p.textContent = body;
    s.appendChild(p);
  }
  if (opts?.open) s.open = true;
  return s;
}

export const sectionFixture: ComponentFixture = {
  id: 'section',
  tag: 'imp-section',
  title: 'Section',
  cohort: 'V0',
  scenarios: [
    {
      id: 'accordion-and-lazy',
      label: 'Exclusive group accordion + lazy first-open keep-alive disclosure',
      render(host) {
        defineStack();
        const wrap = document.createElement('imp-stack') as ImpStack;
        wrap.gap = '2';
        wrap.append(
          makeSec('General', 'Always-mounted active panel.', { open: true, group: 'prefs' }),
          makeSec('Advanced', 'Mounted on first expand and kept alive.', { group: 'prefs', lazy: true }),
          makeSec('Locked', 'Disabled section header.', { group: 'prefs', disabled: true }),
        );
        host.appendChild(wrap);
        return wrap;
      },
    },
  ],
};

export default sectionFixture;
