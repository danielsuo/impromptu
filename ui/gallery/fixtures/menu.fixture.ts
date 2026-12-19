// Gallery Lookbook + Motion Lab fixture for <imp-menu> (ui/SPEC.md §§2.5, 7.3 #95).
import { type ImpMenu, type MenuItem } from '../../components/menu';
import '../../components/menu';

const ITEMS: readonly MenuItem[] = [
  { id: 'rename', label: 'Rename', chord: 'F2' },
  { id: 'duplicate', label: 'Duplicate', chord: 'Mod+D' },
  { kind: 'separator' },
  { kind: 'checkbox', id: 'wrap', label: 'Wrap lines', checked: true, chord: 'Alt+Z' },
  { kind: 'radio', id: 'sort-name', group: 'sort', label: 'Sort by name', checked: true },
  { kind: 'radio', id: 'sort-date', group: 'sort', label: 'Sort by modified', checked: false },
  { kind: 'submenu', id: 'export', label: 'Export as', items: [
    { id: 'export-json', label: 'JSON', chord: 'Mod+Shift+J' },
    { id: 'export-csv', label: 'CSV' },
  ] },
  { kind: 'separator' },
  { id: 'locked', label: 'Locked action', disabled: true },
  { id: 'delete', label: 'Delete', tone: 'danger', chord: 'Mod+Backspace' },
];

export const menuFixture = {
  tag: 'imp-menu',
  title: 'Menu',
  cohort: 'E' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty'] as const,
  render(host: HTMLElement): { readonly element: ImpMenu; readonly trigger: HTMLButtonElement; toggle(open: boolean): void; dispose(): void } {
    const doc = host.ownerDocument;
    const trigger = doc.createElement('button');
    trigger.type = 'button'; trigger.id = 'gallery-menu-trigger'; trigger.textContent = 'Actions';
    const menu = doc.createElement('imp-menu') as ImpMenu;
    menu.setAttribute('aria-label', 'Item actions');
    menu.anchor = trigger;
    menu.items = ITEMS;
    const empty = doc.createElement('imp-menu') as ImpMenu;
    empty.setAttribute('aria-label', 'Empty menu');
    empty.items = [];
    host.append(trigger, menu, empty);
    return {
      element: menu,
      trigger,
      toggle(open: boolean): void { if (open) menu.show(); else menu.hide(); },
      dispose(): void { menu.hide(); empty.hide(); host.replaceChildren(); },
    };
  },
};

export default menuFixture;
