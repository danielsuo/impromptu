// Dev-only gallery fixture for <imp-chip> (excluded from prod asset_manifest.json).
import { type ImpChip } from '../../components/chip';
import '../../components/chip';

export const chipFixture = {
  tag: 'imp-chip',
  title: 'Chip',
  cohort: 'V0' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'invalid'] as const,
  sizes: ['sm', 'md', 'lg'] as const,
  render(host: HTMLElement): { readonly element: ImpChip; dispose(): void } {
    const doc = host.ownerDocument, row = doc.createElement('div');
    row.style.display = 'flex'; row.style.flexWrap = 'wrap'; row.style.gap = 'var(--imp-space-2)';
    const make = (label: string, init: Partial<ImpChip>): ImpChip => {
      const c = Object.assign(doc.createElement('imp-chip') as ImpChip, { textContent: label, ...init });
      c.addEventListener('imp-remove', () => c.remove());
      return c;
    };
    const primary = make('Active', { value: 'active', selected: true, removable: true });
    row.append(
      primary,
      make('Pinned', { value: 'pinned', removable: true }),
      make('Verified', { value: 'verified', tone: 'ok', selected: true }),
      make('Archived', { value: 'archived', disabled: true }),
      make('Syncing', { value: 'syncing', loading: true }),
    );
    host.appendChild(row);
    return { element: primary, dispose(): void { host.replaceChildren(); } };
  },
};
export default chipFixture;
