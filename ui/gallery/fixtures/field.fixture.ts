// Gallery Lookbook fixture for <imp-field> (ui/SPEC.md §7.3 #16).
import { type FieldOrientation, type ImpField } from '../../components/field';
import '../../components/field';
import '../../components/input';
import '../../components/switch';

export const fieldFixture = {
  tag: 'imp-field',
  title: 'Field',
  cohort: 'A' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid'] as const,
  orientations: ['vertical', 'horizontal'] as readonly FieldOrientation[],
  render(host: HTMLElement): { readonly element: ImpField; dispose(): void } {
    const doc = host.ownerDocument;
    const mk = (attrs: Record<string, string>, controlTag: 'imp-input' | 'imp-switch', ctlAttrs: Record<string, string>): ImpField => {
      const f = doc.createElement('imp-field') as ImpField;
      for (const [k, v] of Object.entries(attrs)) f.setAttribute(k, v);
      const c = doc.createElement(controlTag);
      for (const [k, v] of Object.entries(ctlAttrs)) c.setAttribute(k, v);
      f.appendChild(c);
      host.appendChild(f);
      return f;
    };
    const primary = mk({ label: 'Workspace name', hint: 'Lowercase letters, digits, and hyphens.', required: '' }, 'imp-input', { name: 'workspace', placeholder: 'impromptu-dev' });
    mk({ label: 'Contact email', hint: 'Used for digest notifications.', error: 'Enter a valid email address.', required: '' }, 'imp-input', { name: 'email', type: 'email' });
    mk({ label: 'Auto-save', hint: 'Persist drafts every 5 seconds.', orientation: 'horizontal' }, 'imp-switch', { name: 'autosave', checked: '' });
    mk({ label: 'Archived slug', hint: 'Cannot be changed after creation.', disabled: '' }, 'imp-input', { name: 'slug' });
    return { element: primary, dispose(): void { host.replaceChildren(); } };
  },
};

export default fieldFixture;
