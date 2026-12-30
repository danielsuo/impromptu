// Dev-only gallery fixture for <imp-composer> (excluded from prod asset_manifest.json).
import { type ImpComposer, defineComposer } from '../../components/composer';
import type { ComponentFixture } from './plot.fixture';

export const composerFixture: ComponentFixture = {
  id: 'composer',
  tag: 'imp-composer',
  title: 'Composer',
  cohort: 'V0',
  scenarios: [
    {
      id: 'thread-reply',
      label: 'Thread reply composer with @// combobox & attachment chips',
      render(host) {
        defineComposer();
        const el = host.ownerDocument.createElement('imp-composer') as ImpComposer;
        el.target = { id: 'reply-9', label: 'Thread #9', clearable: true };
        el.accept = 'image/*,.txt,.md,.pdf';
        el.maxBytes = 5 * 1024 * 1024;
        el.mentions = [
          { id: 'mira', label: 'mira', description: 'Design lead', trigger: '@' },
          { id: 'alex', label: 'alex', description: 'Systems', trigger: '@' },
          { id: 'summarize', label: 'summarize', description: 'Insert summary template', trigger: '/', insertText: '/summarize' },
        ];
        el.attachments = [{ id: 'att-demo', name: 'notes.md', size: 4_280, type: 'text/markdown' }];
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'disabled',
      label: 'Disabled composer state',
      render(host) {
        defineComposer();
        const el = host.ownerDocument.createElement('imp-composer') as ImpComposer;
        el.disabled = true;
        el.value = 'Archived thread';
        host.appendChild(el);
        return el;
      },
    },
  ],
};

export default composerFixture;
