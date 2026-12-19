// Dev-only gallery Lookbook fixture for Cohort-S #8 <imp-textarea> (excluded from prod asset_manifest.json).
import { type ImpTextarea, defineTextarea } from '../../components/textarea';
import type { ComponentFixture, FixtureHandle } from '../harness';

export const textareaFixture: ComponentFixture<ImpTextarea> = {
  tag: 'imp-textarea',
  title: 'Textarea',
  cohort: 'S',
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid'],
  render(host: HTMLElement): FixtureHandle<ImpTextarea> {
    defineTextarea();
    const doc = host.ownerDocument;
    const mk = (attrs: Record<string, string>, val = ''): ImpTextarea => {
      const el = doc.createElement('imp-textarea') as ImpTextarea;
      for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
      host.appendChild(el);
      if (val) el.value = val;
      return el;
    };
    const primary = mk(
      { name: 'notes', rows: '3', 'max-rows': '6', placeholder: 'Write release notes…', 'aria-label': 'Release notes' },
      'Verified token budget and contrast across light and dark modes.',
    );
    mk(
      { rows: '2', 'max-rows': '4', 'aria-label': 'Capped transcript' },
      'Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6',
    );
    mk({ rows: '3', 'auto-resize': 'false', placeholder: 'Manual resize…', 'aria-label': 'Fixed textarea' }, 'Fixed height');
    mk({ invalid: '', 'aria-label': 'Invalid textarea' }, 'Missing required signature');
    mk({ readonly: '', 'aria-label': 'Read-only textarea' }, 'Immutable audit note');
    mk({ loading: '', 'aria-label': 'Loading textarea' }, 'Syncing draft…');
    mk({ disabled: '', placeholder: 'Archived', 'aria-label': 'Disabled textarea' });
    return { element: primary, dispose(): void { host.replaceChildren(); } };
  },
};

export default textareaFixture;
