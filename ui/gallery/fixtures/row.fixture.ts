// Dev-only gallery Lookbook fixture for Cohort-S #84 <imp-row> (excluded from prod asset_manifest.json).
import { type ImpIcon, defineIcon } from '../../components/icon';
import { type ImpRow, defineRow } from '../../components/row';
import type { ComponentFixture, FixtureHandle } from '../harness';

export const rowFixture: ComponentFixture<ImpRow> = {
  tag: 'imp-row',
  title: 'Row',
  cohort: 'S',
  states: ['rest', 'hover', 'active', 'focus', 'selected', 'disabled'],
  render(host: HTMLElement): FixtureHandle<ImpRow> {
    defineRow();
    defineIcon();
    const doc = host.ownerDocument;
    const mk = (
      title: string,
      subtitle: string,
      opts: { interactive?: boolean; selected?: boolean; disabled?: boolean; icon?: string; trailing?: string } = {},
    ): ImpRow => {
      const row = doc.createElement('imp-row') as ImpRow;
      row.title = title;
      if (subtitle) row.subtitle = subtitle;
      if (opts.interactive) row.interactive = true;
      if (opts.selected) row.selected = true;
      if (opts.disabled) row.disabled = true;
      if (opts.icon) {
        const ic = doc.createElement('imp-icon') as ImpIcon;
        ic.setAttribute('data-slot', 'leading');
        ic.setAttribute('name', opts.icon);
        row.appendChild(ic);
      }
      if (opts.trailing) {
        const tr = doc.createElement('span');
        tr.setAttribute('data-slot', 'trailing');
        tr.textContent = opts.trailing;
        row.appendChild(tr);
      }
      host.appendChild(row);
      return row;
    };
    const primary = mk('Workspace sync', 'Connected to local store', { interactive: true, icon: 'check-circle', trailing: '12 ms' });
    mk('Active session', 'Pinned in left rail', { interactive: true, selected: true, icon: 'info', trailing: '1,248' });
    mk('Static metadata', 'Non-interactive settings summary', { trailing: 'v2.4.0' });
    mk('Archived hook', 'Read-only policy gate', { interactive: true, disabled: true, trailing: '—' });
    return { element: primary, dispose(): void { host.replaceChildren(); } };
  },
};

export default rowFixture;
