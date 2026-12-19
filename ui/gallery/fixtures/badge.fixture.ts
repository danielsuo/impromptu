// Dev-only gallery fixture for <imp-badge> (excluded from prod asset_manifest.json).
import { type BadgeTone, type BadgeVariant, type ImpBadge } from '../../components/badge';
import '../../components/badge';

export const badgeFixture = {
  tag: 'imp-badge',
  title: 'Badge',
  cohort: 'V0' as const,
  states: ['rest', 'dot'] as const,
  sizes: ['sm', 'md', 'lg'] as const,
  render(host: HTMLElement): { readonly element: ImpBadge; dispose(): void } {
    const doc = host.ownerDocument, wrap = doc.createElement('div');
    wrap.style.display = 'flex'; wrap.style.flexWrap = 'wrap'; wrap.style.gap = 'var(--imp-space-2)';
    const tones: readonly BadgeTone[] = ['neutral', 'accent', 'ok', 'warn', 'danger', 'info'];
    const variants: readonly BadgeVariant[] = ['soft', 'solid', 'outline', 'dot'];
    let first: ImpBadge | null = null;
    for (const variant of variants) for (const tone of tones) {
      const b = doc.createElement('imp-badge') as ImpBadge;
      b.tone = tone; b.variant = variant; b.dot = variant === 'soft'; b.textContent = `${tone} 42`;
      first ??= b; wrap.appendChild(b);
    }
    host.appendChild(wrap);
    return { element: first!, dispose(): void { host.replaceChildren(); } };
  },
};
export default badgeFixture;
