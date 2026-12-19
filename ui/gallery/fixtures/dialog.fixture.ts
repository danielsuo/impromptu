// Gallery Lookbook + Motion Lab fixture for <imp-dialog> (ui/SPEC.md §§2.5, 7.3 #90).
import { type ImpDialog } from '../../components/dialog';
import '../../components/dialog';

export const dialogFixture = {
  tag: 'imp-dialog',
  title: 'Dialog',
  cohort: 'E' as const,
  states: ['rest', 'focus', 'loading'] as const,
  sizes: ['sm', 'md', 'lg'] as const,
  render(host: HTMLElement): { readonly element: ImpDialog; readonly opener: HTMLButtonElement; toggle(open: boolean): void; dispose(): void } {
    const doc = host.ownerDocument;
    const opener = doc.createElement('button'); opener.type = 'button'; opener.textContent = 'Open dialog';
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    dlg.title = 'Rename document';
    dlg.description = 'Updates the display title without moving linked references.';
    const input = doc.createElement('input'); input.type = 'text'; input.value = 'Quarterly notes'; input.setAttribute('aria-label', 'Title');
    const actions = doc.createElement('div'); actions.dataset['slot'] = 'actions';
    const cancel = doc.createElement('button'); cancel.type = 'button'; cancel.textContent = 'Cancel';
    const save = doc.createElement('button'); save.type = 'button'; save.textContent = 'Save';
    cancel.addEventListener('click', () => dlg.close());
    save.addEventListener('click', () => dlg.close());
    opener.addEventListener('click', () => dlg.show());
    actions.append(cancel, save);
    dlg.append(input, actions);
    host.append(opener, dlg);
    return {
      element: dlg,
      opener,
      toggle(open: boolean): void { if (open) dlg.show(); else dlg.close(); },
      dispose(): void { dlg.close(); host.replaceChildren(); },
    };
  },
};

export default dialogFixture;
