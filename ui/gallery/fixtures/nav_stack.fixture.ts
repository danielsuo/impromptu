// Dev-only gallery Lookbook fixture for Cohort-S #98 <imp-nav-stack> (excluded from prod asset_manifest.json).
import { type ImpNavStack, type NavStackEntry, defineNavStack } from '../../components/nav_stack';
import { type ImpRow, defineRow } from '../../components/row';
import type { ComponentFixture, FixtureHandle } from '../harness';

export const navStackFixture: ComponentFixture<ImpNavStack> = {
  tag: 'imp-nav-stack',
  title: 'Navigation Stack',
  cohort: 'S',
  states: ['rest', 'focus'],
  render(host: HTMLElement): FixtureHandle<ImpNavStack> {
    defineNavStack();
    defineRow();
    const doc = host.ownerDocument;
    const nav = doc.createElement('imp-nav-stack') as ImpNavStack;
    nav.setAttribute('aria-label', 'Conversation navigation');
    nav.style.inlineSize = '320px';
    nav.style.blockSize = '220px';

    const rootView = doc.createElement('section');
    const openRow = doc.createElement('imp-row') as ImpRow;
    openRow.title = 'Main channel';
    openRow.subtitle = 'Open reply thread (3 replies)';
    openRow.interactive = true;
    rootView.appendChild(openRow);

    const detailView = doc.createElement('section');
    const backRow = doc.createElement('imp-row') as ImpRow;
    backRow.title = 'Back to channel';
    backRow.subtitle = 'Swipe from inline-start edge or press Escape';
    backRow.interactive = true;
    detailView.appendChild(backRow);

    const rootEntry: NavStackEntry = { id: 'channel', title: 'Main channel', view: rootView };
    const detailEntry: NavStackEntry = { id: 'thread', title: 'Reply thread', view: detailView };

    nav.stack = [rootEntry];
    nav.onPop = () => { nav.stack = nav.stack.slice(0, -1); };
    openRow.addEventListener('imp-action', () => { nav.stack = [rootEntry, detailEntry]; });
    backRow.addEventListener('imp-action', () => { nav.pop('programmatic'); });

    host.appendChild(nav);
    return {
      element: nav,
      toggle(on: boolean): void { nav.stack = on ? [rootEntry, detailEntry] : [rootEntry]; },
      dispose(): void { host.replaceChildren(); },
    };
  },
};

export default navStackFixture;
