// Dev-only gallery fixture for <imp-filter-box> (excluded from prod asset_manifest.json).
import { type ImpFilterBox } from '../../components/filter_box';
import '../../components/filter_box';

export const filterBoxFixture = {
  tag: 'imp-filter-box',
  title: 'Filter Box',
  cohort: 'V0' as const,
  states: ['rest', 'focus', 'disabled'] as const,
  sizes: ['sm', 'md', 'lg'] as const,
  render(host: HTMLElement): { readonly element: ImpFilterBox; dispose(): void } {
    const doc = host.ownerDocument;
    const box = doc.createElement('imp-filter-box') as ImpFilterBox;
    box.open = true;
    box.placeholder = 'Filter items…';
    box.setAttribute('aria-label', 'Filter items');
    box.shortcuts = [
      { id: 'flagged', label: 'Flagged', icon: 'inbox', active: true, count: 3 },
      { id: 'active', label: 'Active', icon: 'refresh-cw', active: false, count: 1 },
    ];
    host.appendChild(box);
    return { element: box, dispose(): void { host.replaceChildren(); } };
  },
};
export default filterBoxFixture;
