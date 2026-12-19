// Gallery Lookbook + Motion Lab fixture for <imp-toast> + toast() (ui/SPEC.md §§2.5, 7.3 #38).
import { type ImpToast, clearToasts, toast } from '../../components/toast';

export const toastFixture = {
  tag: 'imp-toast',
  title: 'Toast',
  cohort: 'E' as const,
  tones: ['neutral', 'info', 'ok', 'warn', 'danger'] as const,
  states: ['rest', 'hover', 'focus'] as const,
  render(host: HTMLElement): { readonly element: ImpToast; readonly opener: HTMLButtonElement; toggle(open: boolean): void; dispose(): void } {
    const doc = host.ownerDocument;
    const opener = doc.createElement('button');
    opener.type = 'button';
    opener.textContent = 'Show toast';
    const preview = doc.createElement('imp-toast') as ImpToast;
    preview.tone = 'ok';
    preview.message = 'Archived item';
    preview.description = 'Moved out of the active list.';
    preview.duration = 0;
    preview.onUndo = () => {};
    let live: ImpToast | null = null;
    const spawn = (): ImpToast => {
      live = toast({
        document: doc,
        title: 'Archived item',
        description: 'Moved out of the active list.',
        tone: 'ok',
        undo: () => {},
      });
      return live;
    };
    opener.addEventListener('click', () => { spawn(); });
    host.append(opener, preview);
    return {
      get element(): ImpToast { return live && !live.dismissed ? live : preview; },
      opener,
      toggle(open: boolean): void {
        if (open) { if (!live || live.dismissed) spawn(); }
        else if (live && !live.dismissed) live.dismiss();
      },
      dispose(): void { clearToasts(doc); host.replaceChildren(); },
    };
  },
};

export default toastFixture;
