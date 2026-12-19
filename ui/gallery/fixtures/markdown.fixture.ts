// Dev-only gallery fixture for <imp-markdown> (excluded from prod asset_manifest.json).
import { type ImpMarkdown } from '../../components/markdown';
import '../../components/markdown';

const SAMPLE = [
  '## Release summary',
  '',
  'Updated **core modules** with `tabular-nums` metrics and [documentation](https://example.com/docs).',
  '',
  '> Keep interfaces small and predictable.',
  '',
  '| Metric | Before | After |',
  '| :--- | ---: | ---: |',
  '| Latency | 14.2 ms | 6.1 ms |',
  '| Size | 48 KiB | 29 KiB |',
  '',
  '- [x] Verified accessibility contrast',
  '- [ ] Publish release notes',
  '',
  '```ts',
  'const ready = true;',
  '```',
].join('\n');

export const markdownFixture = {
  tag: 'imp-markdown',
  title: 'Markdown',
  cohort: 'V0' as const,
  states: ['rest', 'streaming', 'embed', 'empty'] as const,
  sizes: ['md'] as const,
  render(host: HTMLElement): { readonly element: ImpMarkdown; dispose(): void } {
    const el = host.ownerDocument.createElement('imp-markdown') as ImpMarkdown;
    el.src = SAMPLE;
    host.appendChild(el);
    return { element: el, dispose(): void { host.replaceChildren(); } };
  },
};
export default markdownFixture;
