// Gallery Lookbook + Motion Lab fixture for Flagship Exemplar #2 <imp-input> (ui/SPEC.md §§7.1, 7.3 #6).
import { svgEl } from '../../components/element';
import { type ImpInput, type InputSize, type InputType } from '../../components/input';
import '../../components/input';

export const inputFixture = {
  tag: 'imp-input',
  title: 'Input',
  exemplar: 2 as const,
  cohort: 'A' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid'] as const,
  types: ['text', 'search', 'email', 'url', 'password', 'tel', 'number'] as readonly InputType[],
  sizes: ['sm', 'md', 'lg'] as readonly InputSize[],
  render(host: HTMLElement): { readonly element: ImpInput; dispose(): void } {
    const doc = host.ownerDocument;
    const mk = (attrs: Record<string, string>, val = ''): ImpInput => {
      const el = doc.createElement('imp-input') as ImpInput;
      for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
      host.appendChild(el);
      if (val) el.value = val;
      return el;
    };
    const primary = mk({ name: 'handle', placeholder: 'Enter handle…', clearable: '', 'aria-label': 'Handle' }, 'ada');
    const search = mk({ type: 'search', placeholder: 'Filter runs…', clearable: '', 'aria-label': 'Search runs' }, 'status:ok');
    const lens = svgEl(doc, 'svg', { viewBox: '0 0 16 16', 'data-slot': 'leading' });
    lens.append(svgEl(doc, 'circle', { cx: '7', cy: '7', r: '4' }), svgEl(doc, 'line', { x1: '10', y1: '10', x2: '13.2', y2: '13.2', 'stroke-linecap': 'round' }));
    search.insertBefore(lens, search.firstChild);
    mk({ type: 'password', name: 'token', placeholder: 'API token', 'aria-label': 'API token' }, 'sample-secret');
    mk({ type: 'email', size: 'sm', placeholder: 'name@domain.tld', 'aria-label': 'Small email' });
    mk({ type: 'number', size: 'lg', min: '0', max: '100', 'aria-label': 'Large count' }, '42');
    mk({ invalid: '', 'aria-label': 'Invalid input' }, 'bad value');
    mk({ readonly: '', 'aria-label': 'Read-only input' }, 'immutable');
    mk({ loading: '', 'aria-label': 'Loading input' }, 'resolving…');
    mk({ disabled: '', placeholder: 'Disabled', 'aria-label': 'Disabled input' });
    return { element: primary, dispose(): void { host.replaceChildren(); } };
  },
};

export default inputFixture;
