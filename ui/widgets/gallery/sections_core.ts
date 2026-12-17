/**
 * `@imp/components` Gallery specimens — Categories 1–4:
 * Actions & Navigation, Inputs & Composition, Surfaces & Overlays, Status & Feedback.
 */
import {
  createBadge,
  createBanner,
  createButton,
  createCard,
  createChip,
  createComposer,
  createFab,
  createFeedComposer,
  createField,
  createFilterBar,
  createMenu,
  createPopup,
  createSection,
  createSkeleton,
  createStateCard,
  createStatusDot,
  createTabs,
  createToolbar,
  ICON_PATHS,
  showToast,
} from '@imp/components';
import {createPullToRefresh} from '@imp/motion';
import type {GallerySpecimenDef, GalleryStateMode} from './styles';

function makeBox(cls = 'imp-gal-stage'): HTMLElement {
  const el = document.createElement('div');
  el.className = cls;
  return el;
}

function makeRow(): HTMLElement {
  const el = document.createElement('div');
  el.className = 'imp-gal-row';
  return el;
}

function makeNote(text: string): HTMLElement {
  const p = document.createElement('span');
  p.className = 'imp-gal-spec-desc';
  p.textContent = text;
  return p;
}

/** Specimen definitions for action, input, surface, and status primitives. */
export const CORE_SPECIMENS: readonly GallerySpecimenDef[] = [
  {
    id: 'button',
    tag: 'imp-button',
    title: 'Button',
    category: 'actions',
    summary: 'Filled, tonal, outlined, ghost, danger, icon, pressed, loading, and disabled states.',
    render(state: GalleryStateMode, hooks) {
      const stage = makeBox();
      const variants = makeRow();
      for (const variant of ['filled', 'tonal', 'outlined', 'ghost', 'danger'] as const) {
        variants.appendChild(
          createButton({
            label: variant[0].toUpperCase() + variant.slice(1),
            variant,
            loading: state === 'loading' && variant === 'filled',
            onClick: () => hooks.notify(`Clicked ${variant} button`, 'info'),
          }),
        );
      }
      const states = makeRow();
      states.appendChild(
        createButton({
          label: 'Small',
          size: 'sm',
          icon: 'plus',
          onClick: () => hooks.notify('Created item', 'ok'),
        }),
      );
      states.appendChild(
        createButton({
          label: 'Pressed',
          variant: 'tonal',
          pressed: true,
          onClick: () => hooks.notify('Toggled pressed', 'info'),
        }),
      );
      states.appendChild(createButton({label: 'Loading', variant: 'outlined', loading: true}));
      states.appendChild(createButton({label: 'Disabled', variant: 'tonal', disabled: true}));
      states.appendChild(
        createButton({
          size: 'icon',
          variant: 'ghost',
          icon: 'settings',
          ariaLabel: 'Open settings preview',
          title: 'Icon button',
          onClick: () => hooks.notify('Icon button activated', 'info'),
        }),
      );
      stage.append(variants, states);
      return stage;
    },
  },
  {
    id: 'icon',
    tag: 'imp-icon',
    title: 'Icon',
    category: 'actions',
    summary: 'Built-in monochrome stroke SVG icon set (currentColor, zero external icon fonts).',
    render() {
      const stage = makeBox();
      const grid = document.createElement('div');
      grid.className = 'imp-gal-icon-grid';
      for (const name of Object.keys(ICON_PATHS) as IconName[]) {
        const cell = document.createElement('div');
        cell.className = 'imp-gal-icon-cell';
        const iconEl = document.createElement('imp-icon');
        iconEl.setAttribute('name', name);
        iconEl.setAttribute('size', '16');
        const lbl = document.createElement('span');
        lbl.textContent = name;
        cell.append(iconEl, lbl);
        grid.appendChild(cell);
      }
      stage.appendChild(grid);
      return stage;
    },
  },
  {
    id: 'tabs',
    tag: 'imp-tabs',
    title: 'Tabs & Filter Chips',
    category: 'actions',
    summary: 'Sliding-indicator tabs, pill tabs, badges, disabled tabs, and toggleable chips.',
    render(_state, hooks) {
      const stage = makeBox();
      stage.appendChild(
        createTabs({
          ariaLabel: 'Workspace tabs specimen',
          activeId: 'overview',
          items: [
            {id: 'overview', label: 'Overview', badge: 4},
            {id: 'activity', label: 'Activity', badge: 12},
            {id: 'archived', label: 'Archived', disabled: true},
          ],
          onSelect: (id) => hooks.notify(`Selected tab: ${id}`, 'info'),
        }),
      );
      stage.appendChild(
        createTabs({
          ariaLabel: 'Range pill tabs specimen',
          variant: 'pills',
          activeId: '24h',
          items: [
            {id: '1h', label: '1h'},
            {id: '6h', label: '6h'},
            {id: '24h', label: '24h'},
            {id: '7d', label: '7d'},
          ],
          onSelect: (id) => hooks.notify(`Selected window: ${id}`, 'info'),
        }),
      );
      const chips = makeRow();
      chips.append(
        createChip({
          label: 'Active chip',
          pressed: true,
          onClick: () => hooks.notify('Toggled active chip'),
        }),
        createChip({
          label: 'Default chip',
          pressed: false,
          onClick: () => hooks.notify('Toggled default chip'),
        }),
        createChip({label: 'Disabled chip', disabled: true}),
      );
      stage.appendChild(chips);
      return stage;
    },
  },
  {
    id: 'toolbar',
    tag: 'imp-toolbar',
    title: 'Toolbar',
    category: 'actions',
    summary: 'Left/right pane action bar with spacer alignment and status metadata.',
    render(state, hooks) {
      const stage = makeBox();
      stage.appendChild(
        createToolbar(
          [
            createBadge('impromptu', {variant: 'pill'}),
            createBadge(state === 'loading' ? 'syncing' : 'working', {
              variant: 'state',
              state: state === 'loading' ? 'idle' : 'working',
            }),
          ],
          [
            createButton({
              label: 'Refresh',
              size: 'sm',
              variant: 'ghost',
              icon: 'refresh',
              loading: state === 'loading',
              onClick: () => hooks.notify('Refreshed pane', 'ok'),
            }),
            createButton({
              label: 'New',
              size: 'sm',
              variant: 'filled',
              icon: 'plus',
              onClick: () => hooks.notify('Opened create dialog', 'info'),
            }),
          ],
          {ariaLabel: 'Pane toolbar specimen'},
        ),
      );
      return stage;
    },
  },
  {
    id: 'field',
    tag: 'imp-field',
    title: 'Field',
    category: 'inputs',
    summary: 'Labeled text, select, textarea, checkbox, helper hint, validation error, and disabled.',
    render(state) {
      const stage = makeBox();
      stage.appendChild(
        createField({
          label: 'Workspace name',
          type: 'text',
          value: state === 'empty' ? '' : 'impromptu-core',
          placeholder: 'Enter workspace slug…',
          hint: 'Lowercase letters, digits, and hyphens.',
          required: true,
        }),
      );
      stage.appendChild(
        createField({
          label: 'Default model',
          type: 'select',
          value: 'sonnet',
          options: [
            {value: 'sonnet', label: 'Balanced (default)'},
            {value: 'opus', label: 'Deep reasoning'},
            {value: 'haiku', label: 'Fast inner loop'},
          ],
        }),
      );
      stage.appendChild(
        createField({
          label: 'Endpoint URL',
          type: 'url',
          value: 'not-a-valid-url',
          error: 'Enter an https:// URL or localhost origin.',
        }),
      );
      const row = makeRow();
      row.append(
        createField({label: 'Stream live updates', type: 'checkbox', checked: true}),
        createField({
          label: 'Read-only token',
          type: 'text',
          value: 'imp_local_••••',
          disabled: true,
        }),
      );
      stage.appendChild(row);
      return stage;
    },
  },
  {
    id: 'filter-bar',
    tag: 'imp-filter-bar',
    title: 'Filter Bar',
    category: 'inputs',
    summary: 'Facet query parser with boolean operators, autocomplete, chips, sort, and result count.',
    render(state, hooks) {
      const stage = makeBox();
      stage.appendChild(
        createFilterBar({
          query: state === 'empty' ? 'status:missing' : 'status:working',
          placeholder: 'Filter nodes (status:, owner:, NOT)…',
          chips: [
            {id: 'working', label: 'Working (3)'},
            {id: 'idle', label: 'Idle (5)'},
            {id: 'blocked', label: 'Blocked (1)'},
          ],
          selectedChips: state === 'empty' ? [] : ['working'],
          sortOptions: [
            {id: 'updated', label: 'Recently updated'},
            {id: 'priority', label: 'Priority'},
          ],
          sortId: 'updated',
          facets: [
            {
              key: 'status',
              label: 'Status',
              values: [{value: 'working'}, {value: 'idle'}, {value: 'blocked'}],
            },
          ],
          enableOperators: true,
          enableAutocomplete: true,
          resultCount: state === 'empty' ? 0 : 3,
          onChange: (next) => {
            if (next.query) hooks.notify(`Filter: ${next.query}`, 'info');
          },
        }),
      );
      return stage;
    },
  },
  {
    id: 'composer',
    tag: 'imp-composer',
    title: 'Composer',
    category: 'inputs',
    summary: 'Rich markdown message composer with formatting bar, @mentions, #tags, and submit.',
    render(_state, hooks) {
      const stage = makeBox();
      stage.appendChild(
        createComposer({
          placeholder: 'Write an update — type @ for agents or # for channels…',
          submitLabel: 'Send',
          rich: true,
          draftKey: null,
          getMentions: () => [
            {handle: 'lead', label: 'lead', insert: '@lead'},
            {handle: 'reviewer', label: 'reviewer', insert: '@reviewer'},
          ],
          getTags: () => [
            {name: 'ui', label: 'ui', insert: '#ui'},
            {name: 'kernel', label: 'kernel', insert: '#kernel'},
          ],
          onSubmit: (trimmed) => {
            hooks.notify(`Submitted: ${trimmed.slice(0, 48)}`, 'ok');
          },
        }),
      );
      return stage;
    },
  },
  {
    id: 'feed-composer',
    tag: 'imp-feed-composer',
    title: 'Feed Composer',
    category: 'inputs',
    summary: 'Pinned header + scrollable feed viewport + docked reply banner and composer.',
    render(state, hooks) {
      const stage = makeBox();
      const shell = createFeedComposer({
        header: createToolbar(
          [createBadge('#design-system', {variant: 'pill'})],
          [makeNote(state === 'empty' ? '0 messages' : '2 messages')],
          {ariaLabel: 'Feed composer header'},
        ),
        banner:
          state === 'loading'
            ? makeNote('agent-ui is drafting a reply…')
            : null,
        feed: {
          loading: state === 'loading',
          loadingText: 'Loading thread…',
          empty: 'No replies in this thread yet',
          items:
            state === 'empty'
              ? []
              : [
                  {
                    key: 'fc-1',
                    author: 'lead',
                    timestampText: '09:14',
                    body: 'Verify light and dark focus contrast on tonal buttons.',
                  },
                  {
                    key: 'fc-2',
                    author: 'worker',
                    timestampText: '09:16',
                    body: 'Verified — 2px accent ring at 2px offset passes across all surfaces.',
                  },
                ],
        },
        composer: {
          placeholder: 'Reply to #design-system…',
          submitLabel: 'Reply',
          draftKey: null,
          onSubmit: (text) => {
            hooks.notify(`Replied: ${text.slice(0, 40)}`, 'ok');
          },
        },
      });
      shell.style.height = '240px';
      stage.appendChild(shell);
      return stage;
    },
  },
  {
    id: 'card',
    tag: 'imp-card',
    title: 'Card',
    category: 'surfaces',
    summary: 'Low/base/high surface elevations plus interactive, selected, and disabled cards.',
    render(_state, hooks) {
      const stage = makeBox();
      stage.append(
        createCard({
          elevation: 'low',
          title: 'Low elevation',
          subtitle: 'Quiet grouped container',
          body: 'Uses OKLCH surface-container hierarchy instead of heavy borders.',
        }),
        createCard({
          elevation: 'base',
          title: 'Interactive selected card',
          subtitle: 'Keyboard focusable + Enter/Space activation',
          interactive: true,
          selected: true,
          actions: createBadge('active', {variant: 'state', state: 'working'}),
          body: 'Click or press Enter to trigger card selection.',
          footer: 'Updated 2m ago',
          onClick: () => hooks.notify('Activated interactive card', 'info'),
        }),
        createCard({
          elevation: 'high',
          title: 'Disabled card',
          subtitle: 'High elevation, non-interactive',
          interactive: true,
          disabled: true,
          body: 'Preserves layout stability while gated.',
        }),
      );
      return stage;
    },
  },
  {
    id: 'section',
    tag: 'imp-section',
    title: 'Section',
    category: 'surfaces',
    summary: 'Collapsible disclosure section with count pill, status badge, and header actions.',
    render(state, hooks) {
      const stage = makeBox();
      stage.appendChild(
        createSection({
          title: 'Active capabilities',
          count: state === 'empty' ? 0 : 3,
          badge: createBadge('verified', {variant: 'state', state: 'working'}),
          collapsible: true,
          collapsed: false,
          actions: [
            createButton({
              label: 'Inspect',
              size: 'sm',
              variant: 'ghost',
              onClick: () => hooks.notify('Inspecting capabilities', 'info'),
            }),
          ],
          content:
            state === 'loading'
              ? createSkeleton({variant: 'list', lines: 2})
              : makeNote(
                  state === 'empty'
                    ? 'No capabilities granted.'
                    : 'store.read · store.write · ui.construct',
                ),
        }),
      );
      return stage;
    },
  },
  {
    id: 'menu',
    tag: 'imp-menu',
    title: 'Menu',
    category: 'surfaces',
    summary: 'Anchored popover menu with Arrow/Home/End/Escape navigation and destructive items.',
    render(_state, hooks) {
      const stage = makeBox();
      const row = makeRow();
      const trigger = createButton({
        label: 'Open menu',
        variant: 'outlined',
        icon: 'more',
      });
      const menu = createMenu({
        role: 'menu',
        ariaLabel: 'Pane actions specimen',
        anchor: trigger,
        items: [
          {id: 'split', label: 'Split right', icon: 'split-h', selected: true},
          {id: 'zoom', label: 'Zoom pane', icon: 'zoom'},
          {id: 'locked', label: 'Pin (locked)', disabled: true},
          {id: 'close', label: 'Close pane', icon: 'close', danger: true},
        ],
        onSelect: (item) => hooks.notify(`Menu action: ${item.label}`, item.danger ? 'warn' : 'info'),
      });
      trigger.addEventListener('click', () => menu.toggle());
      row.append(trigger, makeNote('Supports ArrowUp/Down, Home/End, and Escape.'));
      stage.append(row, menu);
      return stage;
    },
  },
  {
    id: 'popup',
    tag: 'imp-popup',
    title: 'Popup',
    category: 'surfaces',
    summary: 'Top-layer modal and popover dialog with focus trap, Esc dismissal, and focus restore.',
    render(_state, hooks) {
      const stage = makeBox();
      const body = document.createElement('div');
      body.className = 'imp-gal-row';
      const popup = createPopup({
        title: 'Keyboard shortcuts preview',
        open: false,
        width: 'min(420px, 92vw)',
        content: body,
        onClose: () => hooks.notify('Closed popup (focus restored)', 'info'),
      });
      body.append(
        makeNote('Focus stays trapped inside while open; press Escape or Close to dismiss.'),
        createButton({label: 'Close', variant: 'tonal', onClick: () => popup.close()}),
      );
      const trigger = createButton({
        label: 'Open modal popup',
        variant: 'tonal',
        onClick: () => popup.open(),
      });
      const row = makeRow();
      row.append(trigger, makeNote('variant="modal" · top-layer <dialog>'));
      stage.append(row, popup);
      return stage;
    },
  },
  {
    id: 'fab',
    tag: 'imp-fab',
    title: 'Floating Action Button',
    category: 'surfaces',
    summary: 'Compact primary floating action trigger for narrow/mobile viewports.',
    render(_state, hooks) {
      const stage = makeBox('imp-gal-stage imp-gal-fab-box');
      stage.append(
        makeNote('Contained preview (docks bottom-right in workspace panes).'),
        createFab({
          label: '+',
          title: 'Compose new item',
          onClick: () => hooks.notify('FAB triggered', 'ok'),
        }),
      );
      return stage;
    },
  },
  {
    id: 'badge',
    tag: 'imp-badge',
    title: 'Badge & Status Dot',
    category: 'status',
    summary: 'State badges and semantic presence dots across working, idle, stale, and offline.',
    render() {
      const stage = makeBox();
      const badges = makeRow();
      for (const st of ['working', 'idle', 'stale', 'offline'] as const) {
        badges.appendChild(createBadge(st, {variant: 'state', state: st}));
      }
      badges.append(
        createBadge('v0.9', {variant: 'pill'}),
        createBadge('2-way door', {variant: 'pill'}),
      );
      const dots = makeRow();
      for (const st of ['working', 'idle', 'stale', 'offline'] as const) {
        const pair = makeRow();
        pair.append(createStatusDot(st), makeNote(st));
        dots.appendChild(pair);
      }
      stage.append(badges, dots);
      return stage;
    },
  },
  {
    id: 'banner',
    tag: 'imp-banner',
    title: 'Banner',
    category: 'status',
    summary: 'Inline info, ok, warn, and bad callouts with recovery action and dismiss button.',
    render(_state, hooks) {
      const stage = makeBox();
      for (const [tone, title, message] of [
        ['info', 'Live reload active', 'Changes to ui/ update open panes automatically.'],
        ['ok', 'All checks passed', '195 TypeScript modules verified with zero drift.'],
        ['warn', 'Rate limit approaching', '82% of hourly token budget consumed.'],
        ['bad', 'Connection interrupted', 'Retrying event stream with exponential backoff.'],
      ] as const) {
        stage.appendChild(
          createBanner({
            tone,
            title,
            message,
            actionLabel: tone === 'bad' ? 'Retry' : undefined,
            onAction: tone === 'bad' ? () => hooks.notify('Retrying stream…', 'info') : undefined,
            dismissible: tone === 'info',
          }),
        );
      }
      return stage;
    },
  },
  {
    id: 'state-card',
    tag: 'imp-state-card',
    title: 'State Card',
    category: 'status',
    summary: 'Structured empty, loading, error, and info placeholders with optional CTA.',
    render(state, hooks) {
      const stage = makeBox();
      const ordered: ReadonlyArray<StateCardConfig['state']> =
        state === 'empty'
          ? ['empty']
          : state === 'loading'
            ? ['loading']
            : ['empty', 'loading', 'error', 'info'];
      const copy: Record<StateCardConfig['state'], [string, string]> = {
        empty: ['No matching items', 'Clear filters or create a new node to get started.'],
        loading: ['Hydrating workspace', 'Streaming latest events from the local store…'],
        error: ['Store query failed', 'SQLite snapshot was busy; retry is safe and idempotent.'],
        info: ['Read-only preview', 'Changes remain staged until you click Keep.'],
      };
      for (const kind of ordered) {
        const [title, message] = copy[kind];
        stage.appendChild(
          createStateCard({
            state: kind,
            title,
            message,
            actionLabel: kind === 'error' ? 'Retry' : kind === 'empty' ? 'Reset' : undefined,
            onAction: () => hooks.notify(`State card action: ${kind}`, 'info'),
          }),
        );
      }
      return stage;
    },
  },
  {
    id: 'skeleton',
    tag: 'imp-skeleton',
    title: 'Skeleton',
    category: 'status',
    summary: 'Shimmer placeholders for list, key-value, and chart surfaces during initial load.',
    render() {
      const stage = makeBox();
      stage.append(
        createSkeleton({variant: 'list', lines: 3}),
        createSkeleton({variant: 'kv', lines: 2}),
        createSkeleton({variant: 'chart'}),
      );
      return stage;
    },
  },
  {
    id: 'toast',
    tag: 'imp-toast',
    title: 'Toast',
    category: 'status',
    summary: 'Polite aria-live notification pills across info, ok, warn, and err tones.',
    render() {
      const stage = makeBox('imp-gal-stage imp-gal-toast-box');
      const sample = document.createElement('imp-toast');
      sample.className = 'imp-toast ok';
      sample.textContent = 'Layout preset saved to local workspace.';
      const triggers = makeRow();
      for (const level of ['info', 'ok', 'warn', 'err'] as const) {
        triggers.appendChild(
          createButton({
            label: `Toast: ${level}`,
            size: 'sm',
            variant: 'outlined',
            onClick: () => {
              showToast(`Sample ${level} notification from gallery`, level, 2400);
            },
          }),
        );
      }
      stage.append(sample, triggers);
      return stage;
    },
  },
  {
    id: 'pull-to-refresh',
    tag: 'imp-pull-to-refresh',
    title: 'Pull to Refresh',
    category: 'status',
    summary: 'Overscroll refresh gesture indicator with touch/wheel resistance and status pill.',
    render(state, hooks) {
      const stage = makeBox();
      const scroller = document.createElement('div');
      scroller.style.maxHeight = '84px';
      scroller.style.overflowY = 'auto';
      const ptr = createPullToRefresh({
        scroller,
        showStatus: true,
        onRefresh: async () => {
          hooks.notify('Pull-to-refresh completed', 'ok');
        },
      });
      const row = makeRow();
      row.append(
        makeNote('Scrollable surface with gesture damping.'),
        createButton({
          label: 'Simulate refresh',
          size: 'sm',
          variant: 'tonal',
          loading: state === 'loading',
          onClick: () => hooks.notify('Triggered refresh cycle', 'ok'),
        }),
      );
      scroller.append(ptr, row);
      stage.appendChild(scroller);
      return stage;
    },
  },
];
