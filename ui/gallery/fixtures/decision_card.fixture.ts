// Dev-only gallery fixture for <imp-decision-card> (excluded from prod asset_manifest.json).
import { type ImpBadge, defineBadge } from '../../components/badge';
import { type ImpButton, defineButton } from '../../components/button';
import {
  type ImpDecisionCard,
  defineDecisionCard,
  renderDecisionPacket,
  setDecisionLine,
} from '../../components/decision_card';
import { type ImpStack, defineStack } from '../../components/stack';
import type { ComponentFixture } from './plot.fixture';

function makeCard(doc: Document, opts: {
  readonly kind: string;
  readonly badge: string;
  readonly tone: ImpBadge['tone'];
  readonly meta: string;
  readonly age: string;
  readonly title: string;
  readonly origin?: string;
  readonly why?: string;
  readonly promptLabel?: string;
  readonly prompt?: string;
  readonly auxLabel?: string;
  readonly aux?: string;
  readonly actions: readonly string[];
  readonly selected?: boolean;
}): ImpDecisionCard {
  defineBadge();
  defineButton();
  defineDecisionCard();
  const card = doc.createElement('imp-decision-card') as ImpDecisionCard;
  card.kind = opts.kind;
  if (opts.selected) card.selected = true;

  const main = doc.createElement('button');
  main.type = 'button';
  main.className = 'imp-decision-card-main';

  const hd = doc.createElement('span');
  hd.className = 'imp-decision-card-header';
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.size = 'sm';
  b.tone = opts.tone;
  b.textContent = opts.badge;
  const meta = doc.createElement('span');
  meta.className = 'imp-decision-card-meta';
  meta.textContent = opts.meta;
  const age = doc.createElement('span');
  age.className = 'imp-decision-card-age';
  age.textContent = opts.age;
  hd.append(b, meta, age);

  const title = doc.createElement('span');
  title.className = 'imp-decision-card-title';
  title.textContent = opts.title;

  const origin = doc.createElement('span');
  origin.className = 'imp-decision-card-line';
  setDecisionLine(doc, origin, 'From:', opts.origin ?? '');

  const why = doc.createElement('span');
  why.className = 'imp-decision-card-line';
  why.dataset['clamp'] = '2';
  setDecisionLine(doc, why, 'Why:', opts.why ?? '');

  const prompt = doc.createElement('span');
  prompt.className = 'imp-decision-card-line';
  prompt.dataset['clamp'] = '2';
  prompt.dataset['emphasis'] = 'primary';
  setDecisionLine(doc, prompt, opts.promptLabel ?? '', opts.prompt ?? '');

  const aux = doc.createElement('span');
  aux.className = 'imp-decision-card-line';
  setDecisionLine(doc, aux, opts.auxLabel ?? '', opts.aux ?? '');

  main.append(hd, title, origin, why, prompt, aux);

  const acts = doc.createElement('div');
  acts.className = 'imp-decision-card-actions';
  acts.dataset['part'] = 'card-actions';
  for (let i = 0; i < opts.actions.length; i++) {
    const btn = doc.createElement('imp-button') as ImpButton;
    btn.size = 'sm';
    btn.variant = i === 0 ? 'secondary' : 'ghost';
    btn.textContent = opts.actions[i]!;
    acts.append(btn);
  }
  card.append(main, acts);
  return card;
}

export const decisionCardFixture: ComponentFixture = {
  id: 'decision_card',
  tag: 'imp-decision-card',
  title: 'Decision Card',
  cohort: 'V0',
  scenarios: [
    {
      id: 'cards-and-packet',
      label: 'Structured decision & triage cards plus embedded detail packet',
      render(host) {
        const doc = host.ownerDocument;
        defineStack();
        const wrap = doc.createElement('imp-stack') as ImpStack;
        wrap.gap = '2';
        wrap.append(
          makeCard(doc, {
            kind: 'decision',
            badge: 'Decision',
            tone: 'accent',
            meta: 'P1 \u00b7 Tasks \u00b7 lead',
            age: '10m',
            title: 'Choose channel prefix syntax',
            origin: 'Channel routing RFC',
            why: 'Unblocks two queued UI slices.',
            promptLabel: 'Decide:',
            prompt: 'Which prefix should be default?',
            auxLabel: 'Options:',
            aux: '>ch (rec) / #ch',
            actions: ['>ch', 'Options', 'Snooze'],
            selected: true,
          }),
          makeCard(doc, {
            kind: 'triage',
            badge: 'Health check',
            tone: 'warn',
            meta: 'P2 \u00b7 Flywheel',
            age: '25m',
            title: 'UI probe flaked twice in 24h',
            why: 'Non-blocking advisory check had stale results.',
            promptLabel: 'Fix:',
            prompt: 'Add deterministic ready check.',
            auxLabel: 'Trade-off:',
            aux: 'Adds 1.2s to verify.',
            actions: ['Accept', 'Snooze', 'Reject'],
          }),
          renderDecisionPacket(doc, {
            title: 'Choose channel prefix syntax',
            why: 'Unblocks two queued UI slices.',
            question: 'Which prefix should be default?',
            recommendation: '>ch',
            downsides: 'Breaks muscle memory for # users.',
          }),
        );
        host.appendChild(wrap);
        return wrap;
      },
    },
  ],
};

export default decisionCardFixture;
