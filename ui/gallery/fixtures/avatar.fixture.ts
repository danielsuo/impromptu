// Dev-only gallery fixture for <imp-avatar> (excluded from prod asset_manifest.json).
import { type AvatarStatus, type ImpAvatar } from '../../components/avatar';
import '../../components/avatar';

export const avatarFixture = {
  tag: 'imp-avatar',
  title: 'Avatar',
  cohort: 'V0' as const,
  states: ['rest', 'fallback', 'status', 'empty'] as const,
  sizes: ['sm', 'md', 'lg'] as const,
  render(host: HTMLElement): { readonly element: ImpAvatar; dispose(): void } {
    const doc = host.ownerDocument, row = doc.createElement('div');
    row.style.display = 'flex'; row.style.alignItems = 'center'; row.style.gap = 'var(--imp-space-3)';
    const specs: readonly [string, AvatarStatus | undefined, string][] = [
      ['Ada Lovelace', 'online', '/broken-404.png'], ['Grace Hopper', 'busy', ''],
      ['田中', 'idle', ''], ['Linus', 'offline', ''], ['', undefined, ''],
    ];
    const items = specs.map(([name, status, src]) => {
      const el = doc.createElement('imp-avatar') as ImpAvatar;
      el.name = name; if (status) el.status = status; if (src) el.src = src;
      return el;
    });
    row.append(...items); host.appendChild(row);
    return { element: items[0]!, dispose(): void { host.replaceChildren(); } };
  },
};
export default avatarFixture;
