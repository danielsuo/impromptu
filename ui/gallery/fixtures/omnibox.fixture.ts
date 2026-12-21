// Dev-only gallery fixture for <imp-omnibox> (excluded from prod asset_manifest.json).
import { type ImpOmnibox, type OmniboxProvider, defineOmnibox } from '../../components/omnibox';
import type { ComponentFixture } from './plot.fixture';

const DEMO_PROVIDERS: readonly OmniboxProvider[] = [
  {
    id: 'commands',
    triggers: ['?', '/'],
    query: () => [
      { id: 'theme.toggle', label: 'Toggle Theme', description: 'Switch light and dark scheme', category: 'View', icon: 'sun', chords: ['Mod+k t'] },
      { id: 'view.search', label: 'Search Stream', description: 'Filter visible messages', category: 'Navigate', icon: 'search' },
      { id: 'session.reset', label: 'Reset Workspace', description: 'Clear unsaved local state', category: 'Safety', icon: 'trash', door: 'one-way' },
    ],
  },
  {
    id: 'items',
    triggers: ['?'],
    query: () => [{ id: 'release', label: 'release-notes', description: 'Document', category: 'Items' }],
  },
  {
    id: 'mentions',
    triggers: ['@'],
    query: () => [
      { id: 'assistant', label: 'assistant', description: 'Primary collaborator' },
      { id: 'reviewer', label: 'reviewer', description: 'Diff audit' },
    ],
  },
];

export const omniboxFixture: ComponentFixture = {
  id: 'omnibox',
  tag: 'imp-omnibox',
  title: 'Omnibox',
  cohort: 'V0',
  scenarios: [
    {
      id: 'dock-root',
      label: 'Bottom-bar dock at root with ?, /, @ providers',
      render(host) {
        defineOmnibox();
        const el = host.ownerDocument.createElement('imp-omnibox') as ImpOmnibox;
        el.providers = DEMO_PROVIDERS;
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'dock-targeted',
      label: 'Contextual reply target with clearable pill & loading state',
      render(host) {
        defineOmnibox();
        const el = host.ownerDocument.createElement('imp-omnibox') as ImpOmnibox;
        el.target = { id: 'thread-42', label: 'Replying to Mira', clearable: true };
        el.providers = DEMO_PROVIDERS;
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'modal-palette',
      label: 'Top-Layer modal palette mode',
      render(host) {
        defineOmnibox();
        const el = host.ownerDocument.createElement('imp-omnibox') as ImpOmnibox;
        el.mode = 'modal';
        el.providers = DEMO_PROVIDERS;
        host.appendChild(el);
        return el;
      },
    },
  ],
};

export default omniboxFixture;
