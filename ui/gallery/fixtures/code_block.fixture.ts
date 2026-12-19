// Dev-only gallery fixture for <imp-code-block> (excluded from prod asset_manifest.json).
import { type ImpCodeBlock } from '../../components/code_block';
import '../../components/code_block';

const SAMPLE = [
  'export interface Point { readonly x: number; readonly y: number; }',
  'export function distance(a: Point, b: Point): number {',
  '  const dx = a.x - b.x, dy = a.y - b.y;',
  '  return Math.hypot(dx, dy); // Euclidean norm',
  '}',
].join('\n');

export const codeBlockFixture = {
  tag: 'imp-code-block',
  title: 'Code Block',
  cohort: 'V0' as const,
  states: ['rest', 'highlighted', 'copied', 'virtualized'] as const,
  sizes: ['md'] as const,
  render(host: HTMLElement): { readonly element: ImpCodeBlock; dispose(): void } {
    const el = host.ownerDocument.createElement('imp-code-block') as ImpCodeBlock;
    el.language = 'ts'; el.lineNumbers = true; el.highlightLines = '2,4'; el.code = SAMPLE;
    host.appendChild(el);
    return { element: el, dispose(): void { host.replaceChildren(); } };
  },
};
export default codeBlockFixture;
