// Dev-only gallery fixture for <imp-kbd> (excluded from prod asset_manifest.json).
import { type ImpKbd } from '../../components/kbd';
import '../../components/kbd';

export const kbdFixture = {
  tag: 'imp-kbd',
  title: 'Kbd',
  cohort: 'V0' as const,
  states: ['mac', 'other', 'sequence'] as const,
  sizes: ['md'] as const,
  render(host: HTMLElement): { readonly element: ImpKbd; dispose(): void } {
    const doc = host.ownerDocument, row = doc.createElement('div');
    row.style.display = 'flex'; row.style.flexWrap = 'wrap'; row.style.gap = 'var(--imp-space-3)';
    const mac = Object.assign(doc.createElement('imp-kbd') as ImpKbd, { chord: 'Mod+Shift+P', platform: 'mac' as const });
    const win = Object.assign(doc.createElement('imp-kbd') as ImpKbd, { chord: 'Mod+Shift+P', platform: 'other' as const });
    const seq = Object.assign(doc.createElement('imp-kbd') as ImpKbd, { chord: 'g i', platform: 'other' as const });
    row.append(mac, win, seq); host.appendChild(row);
    return { element: mac, dispose(): void { host.replaceChildren(); } };
  },
};
export default kbdFixture;
