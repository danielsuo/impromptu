/**
 * `@imp/components` Gallery specimens — Categories 5–7:
 * Data & Collections, Feeds & Markdown, and Charts, Doors & Motion.
 */
import {
  bindPostMarkdownInteractions,
  createBadge,
  createBoard,
  createButton,
  createConfirmGate,
  createDetailKV,
  createFeed,
  createItemRow,
  createKpiStrip,
  createList,
  createMessageFeed,
  createProposalBar,
  createSkeleton,
  createSparkline,
  createStatusDot,
  createStreamLog,
  createTable,
  createTimeseriesChart,
  createToolbar,
  POST_HIGHLIGHT_OFFLOAD_CHARS,
  renderPostAttachments,
  renderPostMarkdown,
  type FeedItemConfig,
} from '@imp/components';
import {animateEnter, MOTION_DURATION, MOTION_EASING} from '@imp/motion';
import type {GallerySpecimenDef} from './styles';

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
  const span = document.createElement('span');
  span.className = 'imp-gal-spec-desc';
  span.textContent = text;
  return span;
}

interface SampleTask {
  readonly id: string;
  readonly title: string;
  readonly lane: 'todo' | 'active' | 'review' | 'done';
  readonly owner: string;
  readonly latencyMs: number | null;
}

const SAMPLE_TASKS: readonly SampleTask[] = [
  {id: 'T-101', title: 'Virtualize off-screen feed items', lane: 'active', owner: 'worker-1', latencyMs: 4.2},
  {id: 'T-102', title: 'Offload code highlighting to Worker', lane: 'review', owner: 'worker-2', latencyMs: 1.8},
  {id: 'T-103', title: 'Audit light/dark OKLCH focus rings', lane: 'todo', owner: 'reviewer', latencyMs: null},
  {id: 'T-104', title: 'Verify reduced-motion spring budget', lane: 'active', owner: 'worker-3', latencyMs: 6.5},
];

function buildGalleryFeedItems(count: number): FeedItemConfig[] {
  const authors = ['lead', 'worker-1', 'reviewer', 'worker-2'];
  const out: FeedItemConfig[] = [];
  for (let i = 1; i <= count; i++) {
    const author = authors[(i - 1) % authors.length];
    out.push({
      key: `gal-feed-${i}`,
      author,
      role: author === 'lead' ? 'lead' : undefined,
      timestampText: `10:${String(i % 60).padStart(2, '0')}`,
      unread: i === count,
      body: `Message #${i}: keyed <imp-feed> row with content-visibility: auto, measured contain-intrinsic-size cache, and bottom scroll-pin preservation.`,
      chips: i % 5 === 0 ? [{label: `batch-${i}`, tone: i === count ? 'accent' : 'neutral'}] : undefined,
      actions: [{label: 'Reply', ariaLabel: `Reply to message ${i}`, onClick: () => {}}],
    });
  }
  return out;
}

const SAMPLE_MARKDOWN = (() => {
  const lines = [
    'Rendered by **`renderPostMarkdown`** with `@lead`, `#design-system`, inline `content-visibility: auto`, and a heavy fenced Rust snippet offloaded off the main thread:',
    '',
    '```rust',
    '// Worker-offloaded token highlight specimen (zero innerHTML, exact textContent)',
    'pub struct FeedViewport {',
    '    pub total_rows: usize,',
    '    pub intrinsic_px: f64,',
    '    pub stick_to_bottom: bool,',
    '}',
    '',
    'impl FeedViewport {',
    '    pub fn new(total_rows: usize) -> Self {',
    '        Self { total_rows, intrinsic_px: 88.0, stick_to_bottom: true }',
    '    }',
    '    pub fn remaining_budget_ms(&self, elapsed_ms: f64) -> f64 {',
    '        (16.6 - elapsed_ms).max(0.0)',
    '    }',
    '    pub fn describe(&self) -> String {',
    '        format!("rows={} pinned={} est={}px", self.total_rows, self.stick_to_bottom, self.intrinsic_px)',
    '    }',
    '}',
    '```',
  ];
  return lines.join('\n');
})();

/** Specimen definitions for data collections, virtualized feeds, charts, doors, and motion. */
export const DATA_SPECIMENS: readonly GallerySpecimenDef[] = [
  {
    id: 'kpi-strip',
    tag: 'imp-kpi-strip',
    title: 'KPI Strip',
    category: 'data',
    summary: 'Tabular-numeral metric cards with semantic tones, deltas, and drill-down click.',
    render(state, hooks) {
      const stage = makeBox();
      if (state === 'loading') {
        stage.appendChild(createSkeleton({variant: 'kv', lines: 2}));
      }
      stage.appendChild(
        createKpiStrip({
          items: [
            {
              label: 'Primitives',
              value: state === 'empty' ? '—' : 33,
              delta: '100% pure ESM',
              tone: 'accent',
              onClick: () => hooks.notify('33 registered imp-* elements', 'info'),
            },
            {label: 'Frame p95', value: state === 'empty' ? '—' : '4.8 ms', delta: '-62%', tone: 'ok'},
            {label: 'Queue depth', value: state === 'empty' ? '—' : 3, delta: '+1', tone: 'warn'},
            {label: 'Errors', value: state === 'empty' ? '—' : 0, delta: '0 / 24h', tone: 'default'},
          ],
        }),
      );
      return stage;
    },
  },
  {
    id: 'detail-kv',
    tag: 'imp-kv',
    title: 'Detail Key-Value',
    category: 'data',
    summary: 'Aligned metadata definition rows accepting strings, numbers, and primitive nodes.',
    render(state) {
      const stage = makeBox();
      stage.appendChild(
        createDetailKV([
          ['Module', '@imp/components'],
          ['Color space', 'OKLCH light-dark()'],
          [
            'Status',
            createBadge(state === 'loading' ? 'loading' : state === 'empty' ? 'idle' : 'working', {
              variant: 'state',
              state: state === 'loading' || state === 'empty' ? 'idle' : 'working',
            }),
          ],
          ['Highlight threshold', `${POST_HIGHLIGHT_OFFLOAD_CHARS} chars`],
        ]),
      );
      return stage;
    },
  },
  {
    id: 'item-row',
    tag: 'imp-row',
    title: 'Item Row',
    category: 'data',
    summary: 'Dense selectable list row with leading presence dot, mono title, tags, and trailing action.',
    render(_state, hooks) {
      const stage = makeBox();
      stage.append(
        createItemRow({
          selected: true,
          leading: createStatusDot('working'),
          title: 'agent-kernel',
          monoTitle: true,
          tags: [createBadge('working', {variant: 'state', state: 'working'})],
          subtitle: 'Running deterministic verifier stages 1–3',
          trailing: makeNote('12s'),
          onClick: () => hooks.notify('Selected agent-kernel', 'info'),
        }),
        createItemRow({
          leading: createStatusDot('idle'),
          title: 'agent-ui',
          monoTitle: true,
          tags: [createBadge('idle', {variant: 'state', state: 'idle'})],
          subtitle: 'Awaiting next design review mention',
          trailing: makeNote('4m'),
          onClick: () => hooks.notify('Selected agent-ui', 'info'),
        }),
      );
      return stage;
    },
  },
  {
    id: 'list',
    tag: 'imp-list',
    title: 'Keyed List',
    category: 'data',
    summary: 'DOM-reconciled keyed collection with built-in empty state card and loading indicator.',
    render(state, hooks) {
      const stage = makeBox();
      stage.appendChild(
        createList<SampleTask>({
          ariaLabel: 'Sample tasks list',
          gap: 'sm',
          loading: state === 'loading',
          loadingText: 'Loading tasks…',
          empty: {
            state: 'empty',
            title: 'No tasks queued',
            message: 'Assign a card to populate this keyed list.',
          },
          items: state === 'empty' ? [] : SAMPLE_TASKS.slice(0, 3),
          getKey: (item) => item.id,
          renderItem: (item) =>
            createItemRow({
              leading: createStatusDot(item.lane === 'active' ? 'working' : 'idle'),
              title: `${item.id} · ${item.title}`,
              subtitle: `@${item.owner}`,
              trailing: createBadge(item.lane, {variant: 'pill'}),
              onClick: () => hooks.notify(`Opened ${item.id}`, 'info'),
            }),
        }),
      );
      return stage;
    },
  },
  {
    id: 'table',
    tag: 'imp-table',
    title: 'Sortable Table',
    category: 'data',
    summary: 'Interactive column sort, tabular right-aligned numerals, honest null (—), and empty state.',
    render(state, hooks) {
      const stage = makeBox();
      let sortKey = 'id';
      let sortDir: 'asc' | 'desc' = 'asc';
      const rows = state === 'empty' ? [] : [...SAMPLE_TASKS];
      const table = createTable<SampleTask>({
        caption: 'Verification tasks',
        emptyText: 'No rows match the current view.',
        sortKey,
        sortDir,
        getKey: (r) => r.id,
        columns: [
          {key: 'id', label: 'ID', sortable: true, value: (r) => r.id},
          {key: 'title', label: 'Task', sortable: true, value: (r) => r.title},
          {
            key: 'lane',
            label: 'Lane',
            sortable: true,
            value: (r) => r.lane,
            render: (r) =>
              createBadge(r.lane, {
                variant: 'state',
                state: r.lane === 'active' ? 'working' : 'idle',
              }),
          },
          {
            key: 'latencyMs',
            label: 'p95 (ms)',
            numeric: true,
            align: 'right',
            sortable: true,
            value: (r) => r.latencyMs,
            render: (r) => (r.latencyMs == null ? null : r.latencyMs.toFixed(1)),
          },
        ],
        rows,
        onSort: (key, dir) => {
          sortKey = key;
          sortDir = dir;
          const sorted = [...rows].sort((a, b) => {
            const av = a[key as keyof SampleTask] ?? '';
            const bv = b[key as keyof SampleTask] ?? '';
            const cmp = av < bv ? -1 : av > bv ? 1 : 0;
            return dir === 'asc' ? cmp : -cmp;
          });
          table.config = {...table.config, sortKey, sortDir, rows: sorted};
        },
        onRowClick: (r) => hooks.notify(`Selected row ${r.id}`, 'info'),
      });
      if (state === 'loading') {
        stage.appendChild(createSkeleton({variant: 'list', lines: 3}));
      } else {
        stage.appendChild(table);
      }
      return stage;
    },
  },
  {
    id: 'board',
    tag: 'imp-board',
    title: 'Board',
    category: 'data',
    summary: 'Multi-lane kanban board with keyed cards, lane counts, and empty-lane placeholder.',
    render(state) {
      const stage = makeBox();
      stage.appendChild(
        createBoard<SampleTask>({
          ariaLabel: 'Sample kanban board',
          emptyLaneText: 'No cards in lane',
          lanes: [
            {id: 'todo', label: 'Todo', tone: 'idle'},
            {id: 'active', label: 'In Progress', tone: 'working'},
            {id: 'review', label: 'Review', tone: 'neutral'},
            {id: 'done', label: 'Done', tone: 'offline'},
          ],
          items: state === 'empty' ? [] : SAMPLE_TASKS,
          getLane: (item) => item.lane,
          getKey: (item) => item.id,
          renderItem: (item) => {
            const el = document.createElement('div');
            el.textContent = `${item.id} · ${item.title}`;
            el.style.fontSize = 'var(--imp-fs-xs)';
            el.style.padding = 'var(--imp-space-2)';
            el.style.borderRadius = 'var(--imp-radius-sm)';
            el.style.background = 'var(--imp-surface-base)';
            el.style.border = '1px solid var(--imp-hairline)';
            return el;
          },
        }),
      );
      return stage;
    },
  },
  {
    id: 'stream',
    tag: 'imp-stream',
    title: 'Stream Log',
    category: 'data',
    summary: 'Monospace append-optimized event/log stream with honest empty placeholder.',
    render(state) {
      const stage = makeBox();
      stage.appendChild(
        createStreamLog<string>({
          mono: true,
          emptyText: 'No events recorded yet.',
          entries:
            state === 'empty'
              ? []
              : state === 'loading'
                ? ['[00:00.012] connecting to /api/events (awaiting first frame)…']
                : [
                    '[00:00.004] stage 1/3 doctor --strict  ok (0 findings)',
                    '[00:00.318] stage 2/3 build_frontend   ok (195 modules)',
                    '[00:01.204] stage 3/3 ui cdp suite     ok (60fps pinned)',
                  ],
        }),
      );
      return stage;
    },
  },
  {
    id: 'feed',
    tag: 'imp-feed',
    title: 'Virtualized Feed',
    category: 'feeds',
    summary: 'content-visibility: auto + measured contain-intrinsic-size + scroll-pin across 60 rows.',
    render(state, hooks) {
      const stage = makeBox();
      const items = state === 'empty' ? [] : buildGalleryFeedItems(60);
      const viewport = document.createElement('div');
      viewport.className = 'imp-gal-feed-box';
      const feed = createFeed({
        ariaLabel: 'Virtualized feed specimen',
        virtualize: true,
        loading: state === 'loading',
        loadingText: 'Streaming messages…',
        empty: {
          state: 'empty',
          title: 'Channel is quiet',
          message: 'Post the first message to start the feed.',
        },
        items,
      });
      viewport.appendChild(feed);
      const readout = makeNote(
        items.length ? `${items.length} rows · content-visibility: auto active` : '0 rows (empty)',
      );
      readout.dataset.galleryFeedStats = '1';
      const controls = makeRow();
      controls.append(
        createButton({
          label: 'Append live item',
          size: 'sm',
          variant: 'tonal',
          icon: 'plus',
          onClick: () => {
            const next = feed.config.items.length + 1;
            feed.config = {
              ...feed.config,
              loading: false,
              items: [
                ...feed.config.items,
                {
                  key: `gal-feed-${next}`,
                  author: 'worker-live',
                  timestampText: 'now',
                  unread: true,
                  body: `Appended message #${next} while preserving reader scroll position.`,
                },
              ],
            };
            const stats = feed.getVirtualizationStats();
            readout.textContent = `${stats.total} rows (${stats.rendered} rendered, ${stats.skipped} off-screen skipped)`;
            hooks.notify(`Appended message #${next}`, 'ok');
          },
        }),
        createButton({
          label: 'Pin bottom',
          size: 'sm',
          variant: 'ghost',
          onClick: () => {
            feed.scrollToBottom();
            const stats = feed.getVirtualizationStats();
            readout.textContent = `${stats.total} rows (${stats.rendered} rendered, ${stats.skipped} off-screen skipped)`;
          },
        }),
        readout,
      );
      stage.append(controls, viewport);
      return stage;
    },
  },
  {
    id: 'message-feed',
    tag: 'imp-message-feed',
    title: 'Message Feed & Post Markdown',
    category: 'feeds',
    summary: 'Composite channel/thread shell with unread divider, jump pill, and worker-highlighted code.',
    render(state, hooks) {
      const stage = makeBox();
      const box = document.createElement('div');
      box.className = 'imp-gal-msgfeed-box';
      const mdBody = document.createElement('div');
      mdBody.className = 'imp-md';
      mdBody.appendChild(
        renderPostMarkdown(SAMPLE_MARKDOWN, {
          highlightCode: 'auto',
        }),
      );
      const attachments = renderPostAttachments([
        {
          id: 'att-1',
          filename: 'tokens-audit.json',
          mimeType: 'application/json',
          url: '/tokens.css',
        },
      ]);
      if (attachments) mdBody.appendChild(attachments);
      bindPostMarkdownInteractions(mdBody, {
        onMentionClick: (name) => hooks.notify(`Mention: @${name}`, 'info'),
        onChannelClick: (chan) => hooks.notify(`Channel: #${chan}`, 'info'),
      });
      const mf = createMessageFeed({
        header: createToolbar(
          [createBadge('#ui-polish', {variant: 'pill'})],
          [makeNote('Worker highlight + scroll pin')],
          {ariaLabel: 'Message feed specimen header'},
        ),
        loading: state === 'loading',
        loadingText: 'Hydrating channel history…',
        empty: 'No messages in #ui-polish yet.',
        showBeginningLabel: true,
        unreadDividerBeforeKey: 'mf-2',
        items:
          state === 'empty'
            ? []
            : [
                {
                  key: 'mf-1',
                  author: 'lead',
                  role: 'lead',
                  timestampText: '11:02',
                  body: 'Keep main-thread paint unblocked when threads contain large code fences.',
                },
                {
                  key: 'mf-2',
                  author: 'worker-1',
                  timestampText: '11:04',
                  unread: true,
                  body: mdBody,
                },
              ],
        composer: {
          placeholder: 'Message #ui-polish…',
          submitLabel: 'Post',
          draftKey: null,
          onSubmit: (text) => {
            hooks.notify(`Posted to #ui-polish: ${text.slice(0, 40)}`, 'ok');
          },
        },
      });
      mf.style.height = '100%';
      box.appendChild(mf);
      stage.appendChild(box);
      return stage;
    },
  },
  {
    id: 'sparkline',
    tag: 'imp-sparkline',
    title: 'Sparkline',
    category: 'charts',
    summary: 'Pure SVG inline trendlines with accent/ok/warn/bad tones, null gaps, and min/max dots.',
    render(state) {
      const stage = makeBox();
      const row = makeRow();
      const empty = state === 'empty';
      for (const [tone, label, values] of [
        ['accent', 'Throughput', [12, 18, 15, 24, 29, 27, 34]],
        ['ok', 'Frame rate', [59, 60, 60, 58, 60, 60, 60]],
        ['warn', 'Queue (gap)', [2, 4, null, 7, 5, 3, 2]],
        ['bad', 'Retries', [0, 1, 0, 3, 1, 0, 0]],
      ] as const) {
        row.appendChild(
          createSparkline({
            values: empty ? [] : values,
            tone,
            label,
            fill: true,
            showMinMax: true,
            width: 112,
            height: 30,
          }),
        );
      }
      stage.appendChild(row);
      return stage;
    },
  },
  {
    id: 'timeseries-chart',
    tag: 'imp-timeseries-chart',
    title: 'Time-Series Chart',
    category: 'charts',
    summary: 'Single-Y-axis native-unit chart with legend toggles, threshold line, hover crosshair, and empty state.',
    render(state) {
      const stage = makeBox();
      if (state === 'loading') {
        stage.appendChild(createSkeleton({variant: 'chart'}));
        return stage;
      }
      const baseTs = Date.UTC(2026, 11, 12, 8, 0, 0);
      const pts = (vals: ReadonlyArray<number | null>) =>
        vals.map((value, idx) => ({tsMs: baseTs + idx * 600_000, value}));
      stage.appendChild(
        createTimeseriesChart({
          ariaLabel: 'Frame render latency time-series',
          yUnit: 'ms',
          height: 170,
          emptyText: 'No latency samples in selected window.',
          thresholds: [{value: 16.6, label: '60fps budget (16.6 ms)', strokeStyle: 'dashed'}],
          series:
            state === 'empty'
              ? []
              : [
                  {
                    key: 'p95',
                    label: 'p95 frame',
                    color: 'var(--imp-chart-1)',
                    fillArea: true,
                    points: pts([6.2, 5.8, 7.1, 4.9, 5.1, 4.6, 4.8]),
                  },
                  {
                    key: 'p50',
                    label: 'p50 frame',
                    color: 'var(--imp-chart-2)',
                    strokeStyle: 'dashed',
                    points: pts([2.4, 2.2, 2.5, 2.0, 2.1, 1.9, 2.0]),
                  },
                ],
        }),
      );
      return stage;
    },
  },
  {
    id: 'proposal-bar',
    tag: 'imp-proposal-bar',
    title: 'Proposal Bar',
    category: 'charts',
    summary: 'Two-Way door provenance + capability pills + Keep / Pin / Refine / Undo / Save as Skill.',
    render(state, hooks) {
      const stage = makeBox();
      stage.appendChild(
        createProposalBar({
          title: 'Constructed layout preview',
          summary: 'Split right pane with filtered task board.',
          provenance: 'command-palette · local',
          capabilities: ['store.read', 'ui.layout'],
          hasUndo: true,
          busy: state === 'loading',
          onKeep: () => hooks.notify('Kept proposal', 'ok'),
          onPin: () => hooks.notify('Pinned view', 'info'),
          onRefine: () => hooks.notify('Refining proposal…', 'info'),
          onUndo: () => hooks.notify('Reverted proposal', 'warn'),
          onSaveAsSkill: () => hooks.notify('Saved view as skill', 'ok'),
        }),
      );
      return stage;
    },
  },
  {
    id: 'confirm-gate',
    tag: 'imp-confirm-gate',
    title: 'Confirm Gate (One-Way Door)',
    category: 'charts',
    summary: 'Explicit blast-radius confirmation modal for destructive or external One-Way actions.',
    render(_state, hooks) {
      const stage = makeBox();
      const gate = createConfirmGate({
        title: 'Delete archived snapshot?',
        summary: 'Removes the local snapshot file permanently. Active store events are untouched.',
        bannerTitle: 'Irreversible local deletion',
        target: 'snapshots/2026-12-01.db',
        tone: 'bad',
        capabilities: ['fs.delete'],
        details: [
          ['Door class', 'One-Way'],
          ['Size', '14.2 MiB'],
        ],
        actionLabel: 'Delete snapshot',
        cancelLabel: 'Cancel',
        open: false,
        onConfirm: () => hooks.notify('Confirmed One-Way door (dry-run)', 'warn'),
        onCancel: () => hooks.notify('Cancelled One-Way door', 'info'),
      });
      const row = makeRow();
      row.append(
        createButton({
          label: 'Preview One-Way gate',
          variant: 'danger',
          onClick: () => {
            gate.config = {...gate.config, open: true};
          },
        }),
        makeNote('Lists target + capabilities + Escape cancel.'),
      );
      stage.append(row, gate);
      return stage;
    },
  },
  {
    id: 'motion',
    tag: 'imp-motion',
    title: 'Motion & Surface Tokens',
    category: 'charts',
    summary: 'Calibrated @imp/motion durations/easings and 5-step OKLCH surface hierarchy.',
    render(_state, hooks) {
      const stage = makeBox();
      const track = document.createElement('div');
      track.className = 'imp-gal-motion-track';
      const puck = document.createElement('div');
      puck.className = 'imp-gal-motion-puck';
      const meta = document.createElement('span');
      meta.className = 'imp-gal-motion-label';
      meta.textContent = `fast=${MOTION_DURATION.fast}ms · enter=${MOTION_DURATION.enter}ms · spring=${MOTION_DURATION.spring}ms`;
      track.append(puck, meta);

      const replay = createButton({
        label: 'Replay motion',
        size: 'sm',
        variant: 'tonal',
        onClick: () => {
          if (hooks.isReducedMotion()) {
            hooks.notify('Reduced motion enabled — instant settle', 'info');
            return;
          }
          animateEnter(stage);
          if (typeof puck.animate === 'function') {
            puck.animate(
              [{transform: 'translateX(0)'}, {transform: 'translateX(96px)'}, {transform: 'translateX(0)'}],
              {duration: MOTION_DURATION.spring * 2, easing: MOTION_EASING.springSettled},
            );
          }
        },
      });

      const swatches = document.createElement('div');
      swatches.className = 'imp-gal-swatches';
      for (const [name, token] of [
        ['canvas', '--imp-surface-canvas'],
        ['low', '--imp-surface-low'],
        ['base', '--imp-surface-base'],
        ['high', '--imp-surface-high'],
        ['highest', '--imp-surface-highest'],
      ] as const) {
        const sw = document.createElement('div');
        sw.className = 'imp-gal-swatch';
        sw.style.background = `var(${token})`;
        sw.textContent = name;
        swatches.appendChild(sw);
      }
      const row = makeRow();
      row.appendChild(replay);
      stage.append(track, row, swatches);
      return stage;
    },
  },
  {
    id: 'core-palette',
    tag: 'imp-tokens',
    title: 'Semantic & Chart Tokens',
    category: 'core-styles',
    summary: 'OKLCH 60/30/10 semantic container pairs, hairlines, and 8-slot chart palette from @imp/tokens.css.',
    render() {
      const stage = makeBox();
      const semanticGrid = document.createElement('div');
      semanticGrid.className = 'imp-gal-swatches';
      for (const [label, bgTok, fgTok] of [
        ['accent', '--imp-accent-container', '--imp-on-accent-container'],
        ['working', '--imp-ok-container', '--imp-on-ok-container'],
        ['waiting', '--imp-warn-container', '--imp-on-warn-container'],
        ['bad', '--imp-bad-container', '--imp-on-bad-container'],
        ['info', '--imp-info-container', '--imp-on-info-container'],
      ] as const) {
        const sw = document.createElement('div');
        sw.className = 'imp-gal-swatch';
        sw.style.background = `var(${bgTok})`;
        sw.style.color = `var(${fgTok})`;
        sw.textContent = label;
        semanticGrid.appendChild(sw);
      }

      const chartRow = document.createElement('div');
      chartRow.className = 'imp-gal-radii-row';
      for (let i = 1; i <= 8; i++) {
        const chip = document.createElement('span');
        chip.className = 'imp-gal-radius-chip';
        chip.style.borderColor = `var(--imp-chart-${i})`;
        chip.style.color = `var(--imp-chart-${i})`;
        chip.textContent = `chart-${i}`;
        chartRow.appendChild(chip);
      }

      stage.append(
        semanticGrid,
        chartRow,
        makeNote('60% neutral tonal canvas · 30% structural hairlines/ink · 10% semantic accent/status.'),
      );
      return stage;
    },
  },
  {
    id: 'core-typography-radii',
    tag: 'imp-grammar',
    title: 'Type Scale, Radii & Spacing',
    category: 'core-styles',
    summary: 'Legible font-size ramp (--imp-fs-2xs..xl), tabular-nums alignment, and concentric 4px radii.',
    render() {
      const stage = makeBox();
      const typeList = document.createElement('div');
      typeList.className = 'imp-gal-type-list';
      for (const [tok, sample] of [
        ['--imp-fs-lg', 'Section Title · 18px'],
        ['--imp-fs-base', 'Primary body copy · 14px'],
        ['--imp-fs-sm', 'Control & list row · 13px'],
        ['--imp-fs-xs', 'Metadata & badge · 12px'],
        ['--imp-fs-2xs', 'Kicker & micro-label · 11px'],
      ] as const) {
        const row = document.createElement('div');
        row.className = 'imp-gal-type-row';
        const txt = document.createElement('span');
        txt.style.fontSize = `var(${tok})`;
        txt.textContent = sample;
        const meta = document.createElement('span');
        meta.className = 'imp-gal-type-meta';
        meta.textContent = tok;
        row.append(txt, meta);
        typeList.appendChild(row);
      }

      const radiiRow = document.createElement('div');
      radiiRow.className = 'imp-gal-radii-row';
      for (const [label, rTok] of [
        ['xs 4px', '--imp-radius-xs'],
        ['sm 6px', '--imp-radius-sm'],
        ['md 8px', '--imp-radius-md'],
        ['lg 10px', '--imp-radius-lg'],
        ['xl 14px', '--imp-radius-xl'],
        ['pill', '--imp-radius-pill'],
      ] as const) {
        const chip = document.createElement('span');
        chip.className = 'imp-gal-radius-chip';
        chip.style.borderRadius = `var(${rTok})`;
        chip.textContent = label;
        radiiRow.appendChild(chip);
      }

      stage.append(typeList, radiiRow);
      return stage;
    },
  },
];
