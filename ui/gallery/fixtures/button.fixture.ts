// Gallery Lookbook + Motion Lab fixture for Flagship Exemplar #1 <imp-button> (ui/SPEC.md §§7.1, 7.3 #1).
import { type ButtonSize, type ButtonTone, type ButtonVariant, type ImpButton } from '../../components/button';
import '../../components/button';
import { svgEl } from '../../components/element';

export const buttonFixture = {
  tag: 'imp-button',
  title: 'Button',
  exemplar: 1 as const,
  cohort: 'A' as const,
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid'] as const,
  variants: ['primary', 'secondary', 'outline', 'ghost', 'danger'] as readonly ButtonVariant[],
  sizes: ['sm', 'md', 'lg'] as readonly ButtonSize[],
  tones: ['neutral', 'accent', 'ok', 'warn', 'danger', 'info'] as readonly ButtonTone[],
  render(host: HTMLElement): { readonly element: ImpButton; dispose(): void } {
    const doc = host.ownerDocument;
    const mk = (label: string, attrs: Record<string, string>): ImpButton => {
      const el = doc.createElement('imp-button') as ImpButton;
      for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
      if (label) el.textContent = label;
      host.appendChild(el);
      return el;
    };
    const primary = mk('Save changes', { variant: 'primary' });
    for (const v of ['secondary', 'outline', 'ghost', 'danger'] as const) mk(v[0]!.toUpperCase() + v.slice(1), { variant: v });
    for (const s of ['sm', 'md', 'lg'] as const) mk(`Size ${s}`, { variant: 'secondary', size: s });
    for (const t of ['ok', 'warn', 'info'] as const) mk(`Tone ${t}`, { variant: 'outline', tone: t });
    mk('Saving', { variant: 'primary', loading: '' });
    mk('Disabled', { variant: 'secondary', disabled: '' });
    mk('Copy hash', { variant: 'outline', copy: 'sha256:impromptu-v2' });
    const iconBtn = mk('', { variant: 'ghost', 'icon-only': '', 'aria-label': 'Add item' });
    const plus = svgEl(doc, 'svg', { viewBox: '0 0 16 16' });
    plus.append(
      svgEl(doc, 'line', { x1: '8', y1: '3.5', x2: '8', y2: '12.5', 'stroke-linecap': 'round' }),
      svgEl(doc, 'line', { x1: '3.5', y1: '8', x2: '12.5', y2: '8', 'stroke-linecap': 'round' }),
    );
    iconBtn.insertBefore(plus, iconBtn.firstChild);
    return { element: primary, dispose(): void { host.replaceChildren(); } };
  },
};

export default buttonFixture;
