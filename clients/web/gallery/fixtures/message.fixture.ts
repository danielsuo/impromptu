// Dev-only gallery fixture for <imp-message> (excluded from prod asset_manifest.json).
import { type ImpMessage, defineMessage } from '../../components/message';
import type { ComponentFixture } from './plot.fixture';

const TS = Date.UTC(2026, 5, 1, 16, 24, 0);

export const messageFixture: ComponentFixture = {
  id: 'message',
  tag: 'imp-message',
  title: 'Message',
  cohort: 'V0',
  scenarios: [
    {
      id: 'editorial-markdown',
      label: 'Sent message with markdown body, hover actions & thread count',
      render(host) {
        defineMessage();
        const doc = host.ownerDocument;
        const el = doc.createElement('imp-message') as ImpMessage;
        el.author = 'Mira Chen';
        el.timestamp = TS;
        el.replyCount = 3;
        el.body = 'Verified **latency p95** dropped to `6.4 ms` across all three themes.';
        const copy = Object.assign(doc.createElement('button'), { type: 'button' as const, textContent: 'Copy' });
        copy.dataset['slot'] = 'actions';
        el.appendChild(copy);
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'failed-and-tainted',
      label: 'Failed delivery with retry and tainted provenance badge',
      render(host) {
        defineMessage();
        const el = host.ownerDocument.createElement('imp-message') as ImpMessage;
        el.author = 'External webhook';
        el.timestamp = TS + 60_000;
        el.status = 'failed';
        el.tainted = true;
        el.body = 'Quoted external payload awaiting explicit confirmation.';
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'streaming',
      label: 'Streaming response with reduced-motion-safe pulse',
      render(host) {
        defineMessage();
        const el = host.ownerDocument.createElement('imp-message') as ImpMessage;
        el.author = 'Assistant';
        el.timestamp = TS + 120_000;
        el.status = 'streaming';
        el.body = 'Synthesizing benchmark summary…';
        host.appendChild(el);
        return el;
      },
    },
  ],
};

export default messageFixture;
