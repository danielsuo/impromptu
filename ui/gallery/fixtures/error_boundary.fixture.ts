// Dev-only gallery fixture for <imp-error-boundary> (excluded from prod asset_manifest.json).
import { type ImpErrorBoundary } from '../../components/error_boundary';
import '../../components/error_boundary';

export const errorBoundaryFixture = {
  tag: 'imp-error-boundary',
  title: 'Error Boundary',
  cohort: 'V0' as const,
  states: ['healthy', 'error', 'recovered'] as const,
  sizes: ['md'] as const,
  render(host: HTMLElement): { readonly element: ImpErrorBoundary; dispose(): void } {
    const doc = host.ownerDocument, el = doc.createElement('imp-error-boundary') as ImpErrorBoundary;
    el.scope = 'preview'; el.fallbackTitle = 'Panel paused';
    let fail = true;
    el.mount(() => {
      if (fail) { fail = false; throw new Error('Synthetic fixture fault'); }
      return Object.assign(doc.createElement('p'), { textContent: 'Panel recovered cleanly.' });
    });
    host.appendChild(el);
    return { element: el, dispose(): void { host.replaceChildren(); } };
  },
};
export default errorBoundaryFixture;
