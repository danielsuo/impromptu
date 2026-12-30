// Dev-only gallery fixture for <imp-confirm-gate> (excluded from prod asset_manifest.json).
import { type ImpConfirmGate } from '../../components/confirm_gate';
import '../../components/confirm_gate';

export const confirmGateFixture = {
  tag: 'imp-confirm-gate',
  title: 'Confirm Gate',
  cohort: 'V0' as const,
  states: ['rest', 'match', 'loading', 'inline'] as const,
  sizes: ['md'] as const,
  render(host: HTMLElement): { readonly element: ImpConfirmGate; readonly opener: HTMLButtonElement; dispose(): void } {
    const doc = host.ownerDocument;
    const opener = Object.assign(doc.createElement('button'), { type: 'button' as const, textContent: 'Delete archive' });
    const gate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
    gate.title = 'Delete archive'; gate.description = 'Permanently removes 128 stored snapshots.';
    gate.confirmLabel = 'Delete'; gate.tone = 'danger'; gate.requireMatch = 'delete-archive';
    opener.addEventListener('click', () => { gate.open = true; });
    host.append(opener, gate);
    return { element: gate, opener, dispose(): void { gate.open = false; host.replaceChildren(); } };
  },
};
export default confirmGateFixture;
