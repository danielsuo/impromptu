// Dev-only gallery fixture for <imp-icon> (excluded from prod asset_manifest.json).
import { type ImpIcon, listIcons } from '../../components/icon';
import '../../components/icon';

export const iconFixture = {
  tag: 'imp-icon',
  title: 'Icon',
  cohort: 'V0' as const,
  states: ['rest', 'labelled', 'rtl'] as const,
  sizes: ['sm', 'md', 'lg'] as const,
  render(host: HTMLElement): { readonly element: ImpIcon; dispose(): void } {
    const doc = host.ownerDocument, grid = doc.createElement('div');
    grid.style.display = 'flex'; grid.style.flexWrap = 'wrap'; grid.style.gap = 'var(--imp-space-3)';
    let first: ImpIcon | null = null;
    for (const name of listIcons()) {
      const el = doc.createElement('imp-icon') as ImpIcon;
      el.name = name;
      if (name === 'message-square-warning') el.label = 'Send feedback';
      first ??= el; grid.appendChild(el);
    }
    host.appendChild(grid);
    return { element: first!, dispose(): void { host.replaceChildren(); } };
  },
};
export default iconFixture;
