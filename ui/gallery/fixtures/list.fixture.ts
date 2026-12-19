// Dev-only gallery Lookbook fixture for Cohort-S #83 <imp-list> (excluded from prod asset_manifest.json).
import { type ImpList, defineList } from '../../components/list';
import type { ComponentFixture, FixtureHandle } from '../harness';

interface DemoItem {
  readonly id: string;
  readonly title: string;
  readonly subtitle: string;
  readonly trailing: string;
  readonly disabled?: boolean;
}

const SAMPLE: readonly DemoItem[] = [
  { id: 'item-1', title: 'Overview', subtitle: 'Pinned workspace summary', trailing: '12' },
  { id: 'item-2', title: 'Active runs', subtitle: 'Streaming telemetry feed', trailing: '4' },
  { id: 'item-3', title: 'Queued checks', subtitle: 'Awaiting runner slot', trailing: '19' },
  { id: 'item-4', title: 'Archived baseline', subtitle: 'Locked snapshot', trailing: '—', disabled: true },
  { id: 'item-5', title: 'Audit trail', subtitle: 'Local-first event log', trailing: '1,024' },
];

export const listFixture: ComponentFixture<ImpList<DemoItem>> = {
  tag: 'imp-list',
  title: 'List',
  cohort: 'S',
  states: ['rest', 'focus', 'selected', 'disabled', 'loading', 'empty'],
  render(host: HTMLElement): FixtureHandle<ImpList<DemoItem>> {
    defineList();
    const doc = host.ownerDocument;
    const list = doc.createElement('imp-list') as ImpList<DemoItem>;
    list.setAttribute('aria-label', 'Workspace sections');
    list.style.blockSize = '220px';
    list.selection = 'multiple';
    list.items = SAMPLE;
    list.selectedKeys = ['item-2'];

    const empty = doc.createElement('imp-list') as ImpList<DemoItem>;
    empty.setAttribute('aria-label', 'Empty list');
    const msg = doc.createElement('div');
    msg.setAttribute('data-slot', 'empty');
    msg.textContent = 'No matching entries';
    empty.appendChild(msg);
    empty.items = [];

    host.append(list, empty);
    return { element: list, dispose(): void { host.replaceChildren(); } };
  },
};

export default listFixture;
