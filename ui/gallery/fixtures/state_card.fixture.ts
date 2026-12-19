// Dev-only gallery fixture for <imp-state-card> (excluded from prod asset_manifest.json).
import { type ImpStateCard, type StateCardKind } from '../../components/state_card';
import '../../components/state_card';

export const stateCardFixture = {
  tag: 'imp-state-card',
  title: 'State Card',
  cohort: 'V0' as const,
  states: ['empty', 'error', 'offline'] as const,
  sizes: ['md'] as const,
  render(host: HTMLElement): { readonly element: ImpStateCard; dispose(): void } {
    const doc = host.ownerDocument, col = doc.createElement('div');
    col.style.display = 'grid'; col.style.gap = 'var(--imp-space-3)';
    const items = ([
      ['empty', 'No matching entries', 'Adjust your filter or create a new item.'],
      ['error', 'Could not load view', 'The upstream response timed out after 5 seconds.'],
      ['offline', 'Connection paused', 'Queued edits will sync automatically when back online.'],
    ] as readonly [StateCardKind, string, string][]).map(([kind, title, description]) => {
      const card = doc.createElement('imp-state-card') as ImpStateCard;
      card.kind = kind; card.title = title; card.description = description;
      const acts = doc.createElement('div'); acts.dataset['slot'] = 'actions';
      acts.appendChild(Object.assign(doc.createElement('button'), { type: 'button' as const, textContent: kind === 'empty' ? 'Create' : 'Retry' }));
      card.appendChild(acts);
      return card;
    });
    col.append(...items); host.appendChild(col);
    return { element: items[0]!, dispose(): void { host.replaceChildren(); } };
  },
};
export default stateCardFixture;
