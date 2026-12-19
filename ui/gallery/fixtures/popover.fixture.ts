// Gallery Lookbook + Motion Lab fixture for <imp-popover> + which-key HUD (ui/SPEC.md §§2.5, 3.2, 7.3 #92).
import { type ImpPopover } from '../../components/popover';
import '../../components/popover';
import { createKeyEngine } from '../../core/key';

export const popoverFixture = {
  tag: 'imp-popover',
  title: 'Popover & Which-Key HUD',
  cohort: 'E' as const,
  states: ['rest', 'hover', 'active', 'focus', 'disabled'] as const,
  render(host: HTMLElement): {
    readonly element: ImpPopover;
    readonly hud: ImpPopover;
    readonly trigger: HTMLButtonElement;
    toggle(open: boolean): void;
    dispose(): void;
  } {
    const [doc, ac] = [host.ownerDocument, new AbortController()];
    const trigger = doc.createElement('button');
    trigger.type = 'button'; trigger.textContent = 'Filter details';
    const pop = doc.createElement('imp-popover') as ImpPopover;
    pop.setAttribute('aria-label', 'Filter details');
    pop.arrow = true;
    pop.anchor = trigger;
    const copy = doc.createElement('p'); copy.textContent = 'Anchored Top-Layer surface with origin-aware scale.';
    const act = doc.createElement('button'); act.type = 'button'; act.textContent = 'Apply';
    pop.append(copy, act);

    const titles: Readonly<Record<string, string>> = { 'nav.top': 'Go to top', 'nav.next': 'Go to next' };
    const keys = createKeyEngine({
      platform: 'mac',
      signal: ac.signal,
      target: null,
      getCommandTitle: (id) => titles[id],
      onDispatch: () => {},
    });
    keys.register(
      [{ chord: 'g g', command: 'nav.top' }, { chord: 'g n', command: 'nav.next' }],
      { signal: ac.signal },
    );
    const hud = doc.createElement('imp-popover') as ImpPopover;
    hud.chordSource = keys;

    host.append(trigger, pop, hud);
    return {
      element: pop,
      hud,
      trigger,
      toggle(open: boolean): void { if (open) pop.show(); else pop.hide(); },
      dispose(): void { ac.abort(); pop.hide(); hud.hide(); host.replaceChildren(); },
    };
  },
};

export default popoverFixture;
