// Gallery Lookbook + Motion Lab fixture for <imp-select> (ui/SPEC.md §§2.5, 7.3 #15).
import { type ImpSelect, type SelectEntry } from '../../components/select';
import '../../components/select';

const GROUPED: readonly SelectEntry[] = [
  { label: 'Compact', options: [{ value: 'xs', label: 'Tiny' }, { value: 'sm', label: 'Small' }] },
  { label: 'Standard', options: [{ value: 'md', label: 'Medium default' }, { value: 'lg', label: 'Extended horizontal label' }, { value: 'off', label: 'Unavailable', disabled: true }] },
];

export const selectFixture = {
  tag: 'imp-select',
  title: 'Select',
  cohort: 'E' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid'] as const,
  sizes: ['sm', 'md', 'lg'] as const,
  render(host: HTMLElement): { readonly element: ImpSelect; toggle(open: boolean): void; dispose(): void } {
    const doc = host.ownerDocument;
    const mk = (attrs: Record<string, string>, opts: readonly SelectEntry[]): ImpSelect => {
      const el = doc.createElement('imp-select') as ImpSelect;
      for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
      el.options = opts;
      host.appendChild(el);
      return el;
    };
    const primary = mk({ name: 'scale', value: 'md', 'aria-label': 'Scale' }, GROUPED);
    mk({ size: 'sm', placeholder: 'Choose size…', 'aria-label': 'Small select' }, GROUPED);
    mk({ size: 'lg', value: 'lg', 'aria-label': 'Large select' }, GROUPED);
    mk({ invalid: '', 'aria-label': 'Invalid select' }, GROUPED);
    mk({ loading: '', value: 'sm', 'aria-label': 'Loading select' }, GROUPED);
    mk({ disabled: '', value: 'md', 'aria-label': 'Disabled select' }, GROUPED);
    mk({ placeholder: 'Empty list', 'aria-label': 'Empty select' }, []);
    return {
      element: primary,
      toggle(open: boolean): void { if (open) primary.show(); else primary.hide(); },
      dispose(): void { host.replaceChildren(); },
    };
  },
};

export default selectFixture;
