// Gallery Lookbook + Motion Lab fixture for <imp-switch> (ui/SPEC.md §7.3 #13).
import { type ImpSwitch, type SwitchSize } from '../../components/switch';
import '../../components/switch';

export const switchFixture = {
  tag: 'imp-switch',
  title: 'Switch',
  cohort: 'A' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid'] as const,
  sizes: ['sm', 'md'] as readonly SwitchSize[],
  render(host: HTMLElement): { readonly element: ImpSwitch; toggle(on: boolean): void; dispose(): void } {
    const doc = host.ownerDocument;
    const mk = (label: string, attrs: Record<string, string>): ImpSwitch => {
      const el = doc.createElement('imp-switch') as ImpSwitch;
      for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
      el.appendChild(doc.createTextNode(label));
      host.appendChild(el);
      return el;
    };
    const primary = mk('Live streaming', { name: 'live', checked: '' });
    mk('Quiet hours', { name: 'quiet' });
    mk('Compact toggle', { name: 'compact', size: 'sm', checked: '' });
    mk('Requires consent', { name: 'consent', invalid: '', required: '' });
    mk('Managed by policy', { name: 'managed', checked: '', disabled: '' });
    mk('Disabled off', { name: 'off', disabled: '' });
    return {
      element: primary,
      toggle(on: boolean): void { primary.checked = on; },
      dispose(): void { host.replaceChildren(); },
    };
  },
};

export default switchFixture;
