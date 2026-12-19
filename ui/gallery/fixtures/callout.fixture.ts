// Dev-only gallery fixture for <imp-callout> (excluded from prod asset_manifest.json).
import { type CalloutTone, type ImpCallout } from '../../components/callout';
import '../../components/callout';

export const calloutFixture = {
  tag: 'imp-callout',
  title: 'Callout',
  cohort: 'V0' as const,
  states: ['info', 'success', 'warning', 'danger', 'dismissible'] as const,
  sizes: ['md'] as const,
  render(host: HTMLElement): { readonly element: ImpCallout; dispose(): void } {
    const doc = host.ownerDocument, col = doc.createElement('div');
    col.style.display = 'grid'; col.style.gap = 'var(--imp-space-3)';
    const items = (['info', 'success', 'warning', 'danger'] as readonly CalloutTone[]).map((tone) => {
      const c = doc.createElement('imp-callout') as ImpCallout;
      c.tone = tone; c.title = `${tone[0]!.toUpperCase()}${tone.slice(1)} notice`;
      c.dismissible = tone !== 'danger';
      c.appendChild(doc.createTextNode('Configuration updated with zero interrupted connections.'));
      return c;
    });
    col.append(...items); host.appendChild(col);
    return { element: items[0]!, dispose(): void { host.replaceChildren(); } };
  },
};
export default calloutFixture;
