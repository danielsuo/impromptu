// Gallery Lookbook + Motion Lab fixture for <imp-tooltip> (ui/SPEC.md §§2.5, 7.3 #93).
import { type ImpTooltip, resetTooltipHandoff } from '../../components/tooltip';
import '../../components/tooltip';

export const tooltipFixture = {
  tag: 'imp-tooltip',
  title: 'Tooltip',
  cohort: 'E' as const,
  states: ['rest', 'hover', 'focus', 'disabled'] as const,
  render(host: HTMLElement): { readonly element: ImpTooltip; readonly sibling: ImpTooltip; toggle(open: boolean): void; dispose(): void } {
    const doc = host.ownerDocument;
    const b1 = doc.createElement('button'); b1.type = 'button'; b1.textContent = 'Search';
    const b2 = doc.createElement('button'); b2.type = 'button'; b2.textContent = 'Save';
    const t1 = doc.createElement('imp-tooltip') as ImpTooltip;
    t1.text = 'Find across view'; t1.chord = 'Mod+K'; t1.placement = 'top'; t1.anchor = b1;
    const t2 = doc.createElement('imp-tooltip') as ImpTooltip;
    t2.text = 'Save changes'; t2.chord = 'Mod+S'; t2.placement = 'bottom'; t2.anchor = b2;
    host.append(b1, b2, t1, t2);
    return {
      element: t1,
      sibling: t2,
      toggle(open: boolean): void { if (open) t1.show({ instant: true }); else t1.hide(); },
      dispose(): void { t1.hide(); t2.hide(); resetTooltipHandoff(); host.replaceChildren(); },
    };
  },
};

export default tooltipFixture;
