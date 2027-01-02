import { type ImpButton, defineButton } from '@imp/components/button.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';

/**
 * Replaces skeleton rows that have been up too long with an honest message and a way out.
 * The live connection keeps retrying, and the loader removes this card as soon as data arrives.
 */
export function showLoadStall(pane: HTMLElement): void {
  if (pane.hidden) return;
  const doc = pane.ownerDocument;
  defineStateCard();
  defineButton();
  const card = doc.createElement('imp-state-card') as ImpStateCard;
  card.kind = 'error';
  card.title = 'Still loading';
  card.description = 'No data from the server yet. Impromptu keeps trying, or you can reload now.';
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.size = 'sm';
  btn.variant = 'secondary';
  btn.dataset['action'] = 'reload-stalled';
  btn.dataset['slot'] = 'actions';
  btn.textContent = 'Reload';
  btn.addEventListener('imp-action', () => doc.defaultView?.location.reload());
  card.append(btn);
  pane.removeAttribute('aria-hidden');
  pane.dataset['phase'] = 'stalled';
  pane.replaceChildren(card);
}
