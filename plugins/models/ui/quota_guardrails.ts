import {
  type RenderSlotGuardrailsOptions,
  type SlotGuardrailsSignature,
  buildSlotGuardrailsParts,
  collectGuardrailTransitions,
  formatSlotWindowRange,
  patchSlotGuardrailsAges,
  quotaDomEl,
  resolveSlotWindowRange,
  slotGuardrailsSignature,
} from './quota_model';

export {
  type RenderSlotGuardrailsOptions,
  type SlotGuardrailsSignature,
  collectGuardrailTransitions,
  formatSlotWindowRange,
  patchSlotGuardrailsAges,
  resolveSlotWindowRange,
  slotGuardrailsSignature,
};

export function renderSlotGuardrailsPanel(doc: Document, opts: RenderSlotGuardrailsOptions): HTMLElement {
  const wrap = quotaDomEl(doc, 'div', 'slot-guardrails-panel');
  wrap.dataset['mode'] = 'shared-slot';
  wrap.dataset['compact'] = '';
  const parts = buildSlotGuardrailsParts(doc, opts);
  if (!parts) return wrap;
  const { topBar, grid, transitions } = parts;
  wrap.append(topBar);
  wrap.append(grid);
  if (transitions) wrap.append(transitions);
  return wrap;
}
