// Gallery Lookbook + Motion Lab fixture for <imp-drawer> (ui/SPEC.md §§2.5, 7.3 #91).
import { type ImpDrawer } from '../../components/drawer';
import '../../components/drawer';

export const drawerFixture = {
  tag: 'imp-drawer',
  title: 'Drawer',
  cohort: 'V0' as const,
  states: ['rest', 'active', 'focus', 'loading'] as const,
  sides: ['start', 'end'] as const,
  sizes: ['sm', 'md', 'lg'] as const,
  render(host: HTMLElement): { readonly element: ImpDrawer; readonly opener: HTMLButtonElement; toggle(open: boolean): void; dispose(): void } {
    const doc = host.ownerDocument;
    const opener = doc.createElement('button'); opener.type = 'button'; opener.textContent = 'Open drawer';
    const drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.title = 'Outline';
    drawer.side = 'start';
    const nav = doc.createElement('nav'); nav.setAttribute('aria-label', 'Sections');
    const item = doc.createElement('button'); item.type = 'button'; item.textContent = 'Overview';
    nav.append(item);
    drawer.append(nav);
    opener.addEventListener('click', () => drawer.show());
    host.append(opener, drawer);
    return {
      element: drawer,
      opener,
      toggle(open: boolean): void { if (open) drawer.show(); else drawer.close(); },
      dispose(): void { drawer.close(); host.replaceChildren(); },
    };
  },
};

export default drawerFixture;
