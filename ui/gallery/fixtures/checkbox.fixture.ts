// Gallery Lookbook fixture for <imp-checkbox> (ui/SPEC.md §7.3 #11).
import { type ImpCheckbox } from '../../components/checkbox';
import '../../components/checkbox';

export const checkboxFixture = {
  tag: 'imp-checkbox',
  title: 'Checkbox',
  cohort: 'A' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid'] as const,
  render(host: HTMLElement): { readonly element: ImpCheckbox; dispose(): void } {
    const doc = host.ownerDocument;
    const mk = (label: string, attrs: Record<string, string>): ImpCheckbox => {
      const el = doc.createElement('imp-checkbox') as ImpCheckbox;
      for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
      el.appendChild(doc.createTextNode(label));
      host.appendChild(el);
      return el;
    };
    const primary = mk('Enable deterministic replay', { name: 'replay' });
    mk('Persist audit log', { name: 'audit', checked: '' });
    mk('Select all scopes', { name: 'all', indeterminate: '' });
    mk('Acknowledge terms', { name: 'terms', invalid: '', required: '' });
    mk('Locked option', { name: 'locked', checked: '', disabled: '' });
    mk('Unavailable option', { name: 'off', disabled: '' });
    return { element: primary, dispose(): void { host.replaceChildren(); } };
  },
};

export default checkboxFixture;
