// Gallery Lookbook + Motion Lab fixture for <imp-sheet> (ui/SPEC.md §§2.5, 7.3 #99).
import { type ImpSheet } from '../../components/sheet';
import '../../components/sheet';

export const sheetFixture = {
  tag: 'imp-sheet',
  title: 'Sheet',
  cohort: 'E' as const,
  states: ['rest', 'active', 'focus'] as const,
  sides: ['bottom', 'top', 'start', 'end'] as const,
  render(host: HTMLElement): { readonly element: ImpSheet; readonly opener: HTMLButtonElement; toggle(open: boolean): void; dispose(): void } {
    const doc = host.ownerDocument;
    const opener = doc.createElement('button'); opener.type = 'button'; opener.textContent = 'Open sheet';
    const sheet = doc.createElement('imp-sheet') as ImpSheet;
    sheet.title = 'Inspector';
    sheet.detents = [0.5, 0.92];
    const body = doc.createElement('p');
    body.textContent = 'Drag the handle or use ArrowUp and ArrowDown to snap across detents.';
    sheet.append(body);
    opener.addEventListener('click', () => sheet.show());
    host.append(opener, sheet);
    return {
      element: sheet,
      opener,
      toggle(open: boolean): void { if (open) sheet.show(); else sheet.close(); },
      dispose(): void { sheet.close(); host.replaceChildren(); },
    };
  },
};

export default sheetFixture;
