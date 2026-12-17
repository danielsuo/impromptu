/** Unified Live Runtime Inspector tab inside Settings (0 extra top-level chrome). */

import {
  createBadge,
  createBanner,
  createCard,
  createChip,
  createDetailKV,
  createField,
  createList,
  createSkeleton,
  createStateCard,
  createTabs,
  createToolbar,
} from '@imp/components';

import {createScratchPaneController} from './inspector_scratch';
import {
  doorBadgeState,
  formatInlineValue,
  formatPrettyJson,
  type InspectHookEntry,
  type InspectMethodEntry,
  INSPECTOR_FACETS,
  type InspectorFacet,
  type InspectPayload,
  type InspectPluginEntry,
  type InspectStoreEvent,
  type InspectToolEntry,
  type InspectTraceEntry,
  matchesEventPattern,
  type ScratchMode,
  type UnifiedTraceItem,
} from './inspector_types';
import {formatUptime, mkSettingsBtn, shortenHomePath} from './toml';
import type {SettingsHostAdapter} from './types';

const MAX_LIVE_TRACE = 200;
const HOOK_PROBE_PRESETS = [
  'turn.start',
  'model.before',
  'tool.before',
  'tool.after',
  'turn.done',
];

export interface InspectorTabController {
  patch: (panel: HTMLElement) => void;
  refresh: (force?: boolean) => Promise<void>;
  navigate: (facet: InspectorFacet, query?: string) => void;
  pushStoreEvent: (ev: InspectStoreEvent) => void;
  pushTraceEntry: (tr: InspectTraceEntry) => void;
  flushDeferredTrace: () => void;
  invalidate: () => void;
}

export function createInspectorTabController(ctx: {
  host: SettingsHostAdapter;
  onRenderView: () => void;
}): InspectorTabController {
  const {host} = ctx;
  const scratch = createScratchPaneController(host);

  let data: InspectPayload | null = null;
  let loading = false;
  let traceDirtyWhileHidden = false;
  let errorMsg = '';
  let fetchedAt = 0;
  let inFlight: Promise<void> | null = null;

  let facet: InspectorFacet = 'plugins';
  let filterQuery = '';
  let eventProbe = '';
  let overridesOnly = false;
  let tracePaused = false;
  let liveStream: UnifiedTraceItem[] = [];
  const seenTraceIds = new Set<string>();
  const expandedItems = new Set<string>();

  let refs: {
    versionBadge: HTMLElement;
    summaryRow: HTMLElement;
    warningsHost: HTMLElement;
    facetTabs: ImpTabsElement;
    filterBar: HTMLElement;
    filterInput: HTMLInputElement;
    filterClear: HTMLElement;
    filterCount: HTMLElement;
    overridesLabel: HTMLElement;
    overridesChk: HTMLInputElement;
    traceActions: HTMLElement;
    pauseBtn: HTMLElement;
    skeleton: HTMLElement;
    bodyHost: HTMLElement;
    scratchHost: HTMLElement;
  } | null = null;

  function ingestTraceItem(item: UnifiedTraceItem, prepend: boolean): boolean {
    if (seenTraceIds.has(item.id)) return false;
    seenTraceIds.add(item.id);
    if (prepend) liveStream.unshift(item);
    else liveStream.push(item);
    if (liveStream.length > MAX_LIVE_TRACE) {
      const dropped = liveStream.splice(MAX_LIVE_TRACE);
      for (const d of dropped) seenTraceIds.delete(d.id);
    }
    return true;
  }

  function seedStreamFromPayload(payload: InspectPayload): void {
    const items: UnifiedTraceItem[] = [];
    for (const tr of payload.recent_traces || []) {
      const seq = Number(tr.seq || 0);
      const tsMs = Number(tr.ts_ms || 0);
      items.push({
        id: `turn:${seq}:${tr.agent_id || ''}:${tr.kind}:${tsMs}`,
        stream: 'turn',
        seq,
        tsMs,
        kind: tr.kind || 'trace',
        actor: tr.agent_id || tr.session || 'agent',
        target: tr.turn !== undefined ? `turn ${tr.turn}` : tr.session || '-',
        payload: tr.payload ?? null,
      });
    }
    for (const ev of payload.recent_events || []) {
      items.push({
        id: `store:${ev.seq}`,
        stream: 'store',
        seq: ev.seq,
        tsMs: Number(ev.created_at || 0),
        kind: ev.kind,
        actor: ev.actor || 'store',
        target: ev.target || '-',
        payload: ev.payload ?? null,
      });
    }
    items.sort((a, b) => b.tsMs - a.tsMs || b.seq - a.seq);
    for (const it of items) ingestTraceItem(it, false);
    liveStream.sort((a, b) => b.tsMs - a.tsMs || b.seq - a.seq);
  }

  async function refresh(force = false): Promise<void> {
    if (!force && data && Date.now() - fetchedAt < 15_000) return;
    if (inFlight && !force) return inFlight;
    loading = true;
    errorMsg = '';
    renderBody();
    const task = (async () => {
      try {
        const res = await host.api<InspectPayload & {error?: string}>(
          '/api/inspect',
          {timeoutMs: 8000},
        );
        if (res.ok && res.data && res.data.summary) {
          data = res.data;
          fetchedAt = Date.now();
          errorMsg = '';
          seedStreamFromPayload(res.data);
          scratch.syncCatalog(res.data);
        } else {
          errorMsg =
            res.data?.error || `Failed to load /api/inspect (HTTP ${res.status})`;
        }
      } catch (err) {
        errorMsg =
          err instanceof Error ? err.message : 'Failed to load /api/inspect';
      } finally {
        loading = false;
        renderBody();
      }
    })();
    inFlight = task;
    try {
      await task;
    } finally {
      if (inFlight === task) inFlight = null;
    }
  }

  function jumpTo(next: InspectorFacet, nextQuery = ''): void {
    facet = next;
    if (next === 'hooks' && nextQuery && !nextQuery.includes(' ')) {
      eventProbe = nextQuery;
      filterQuery = '';
    } else if (
      next === 'scratch' &&
      (nextQuery === 'rpc' || nextQuery === 'tool' || nextQuery === 'commit')
    ) {
      scratch.setMode(nextQuery as ScratchMode);
      filterQuery = '';
    } else {
      filterQuery = nextQuery;
      if (nextQuery) {
        expandedItems.add(`${next}:${nextQuery}`);
      }
    }
    renderBody();
  }

  function renderPlugins(body: HTMLElement, q: string): number {
    const list = (data?.plugins || []).filter((p) => {
      if (!q) return true;
      const hay =
        `${p.name} ${p.source} ${p.allowed_capabilities.join(' ')} ${p.emit_allow.join(' ')}`.toLowerCase();
      return hay.includes(q);
    });
    const listEl = createList<InspectPluginEntry>({
      items: list,
      gap: 'sm',
      ariaLabel: 'Inspected plugins',
      getKey: (p) => p.name,
      renderItem: renderPluginRow,
      empty: {
        state: 'empty',
        title: 'No matching plugins',
        message: q
          ? `No plugins match "${filterQuery}".`
          : 'No plugins discovered.',
      },
    });
    if (list.length > 0) listEl.dataset.inspectorList = 'plugins';
    body.appendChild(listEl);
    return list.length;
  }

  function renderPluginRow(p: InspectPluginEntry): HTMLElement {
    const runState = p.runtime?.state || (p.enabled ? 'enabled' : 'disabled');
    const badgeState =
      runState === 'running'
        ? 'ok'
        : runState === 'failed' || p.error
          ? 'bad'
          : p.enabled
            ? 'idle'
            : 'warn';
    const badges: HTMLElement[] = [
      createBadge(runState, {variant: 'state', state: badgeState}),
      createBadge(p.source, {variant: 'pill'}),
    ];
    if (p.version) badges.push(createBadge(`v${p.version}`, {variant: 'pill'}));
    if (p.live_probed) {
      badges.push(createBadge('live rpc', {variant: 'state', state: 'ok'}));
    }
    if (p.runtime?.pid) {
      badges.push(createBadge(`pid ${p.runtime.pid}`, {variant: 'pill'}));
    }
    if (p.runtime?.started_at_ms) {
      badges.push(
        createBadge(`up ${formatUptime(p.runtime.started_at_ms)}`, {
          variant: 'pill',
        }),
      );
    }

    const kvPairs: Array<[string, string]> = [
      [
        'Capabilities',
        p.allowed_capabilities.length > 0
          ? p.allowed_capabilities.join(', ')
          : 'none',
      ],
    ];
    if (p.emit_allow.length > 0) {
      kvPairs.push(['Emit', p.emit_allow.join(', ')]);
    }
    if (p.path) kvPairs.push(['Path', shortenHomePath(p.path)]);
    const kv = createDetailKV(kvPairs);

    const bodyNodes: HTMLElement[] = [kv];
    if (p.error) bodyNodes.push(createBanner({tone: 'bad', message: p.error}));
    for (const w of p.warnings || []) {
      bodyNodes.push(createBanner({tone: 'warn', message: w}));
    }

    const links: HTMLElement[] = [];
    if (p.tools_count > 0) {
      links.push(
        mkSettingsBtn(
          host,
          `${p.tools_count} tool${p.tools_count === 1 ? '' : 's'}`,
          {'data-action': 'inspect-plugin-tools'},
          () => {
            jumpTo('tools', p.name);
          },
        ),
      );
    }
    if (p.hooks_count > 0) {
      links.push(
        mkSettingsBtn(
          host,
          `${p.hooks_count} hook${p.hooks_count === 1 ? '' : 's'}`,
          {'data-action': 'inspect-plugin-hooks'},
          () => {
            eventProbe = '';
            jumpTo('hooks', '');
            filterQuery = p.name;
            renderBody();
          },
        ),
      );
    }
    if (p.tables_count > 0) {
      links.push(
        mkSettingsBtn(
          host,
          `${p.tables_count} table${p.tables_count === 1 ? '' : 's'}`,
          {'data-action': 'inspect-plugin-tables'},
          () => {
            jumpTo('tables', p.name);
          },
        ),
      );
    }
    links.push(
      mkSettingsBtn(
        host,
        'Methods',
        {'data-action': 'inspect-plugin-methods'},
        () => {
          jumpTo('methods', p.name);
        },
      ),
    );
    const counts: HTMLElement[] = [];
    if (p.widgets_count > 0) {
      counts.push(createBadge(`${p.widgets_count} widgets`, {variant: 'pill'}));
    }
    if (p.models_count > 0) {
      counts.push(createBadge(`${p.models_count} models`, {variant: 'pill'}));
    }
    if (p.skills_count > 0) {
      counts.push(createBadge(`${p.skills_count} skills`, {variant: 'pill'}));
    }
    const footer = createToolbar(links, counts, {
      ariaLabel: `Inspector links for ${p.name}`,
    });

    const card = createCard({
      elevation: 'low',
      className: 'w-insp-item',
      title: p.name,
      actions: badges,
      body: bodyNodes,
      footer,
    });
    card.dataset.inspectPlugin = p.name;
    return card;
  }

  function renderHooks(body: HTMLElement, q: string): number {
    const probeField = createField({
      label: 'Match hooks against event kind',
      type: 'search',
      placeholder:
        'Test event kind firing chain (e.g. turn.start, tool.after)…',
      value: eventProbe,
      onInput: (val) => {
        eventProbe = val;
        renderBody();
        const next = refs?.bodyHost.querySelector<HTMLInputElement>(
          '[data-inspector-event-probe]',
        );
        if (next) {
          next.focus();
          next.setSelectionRange(eventProbe.length, eventProbe.length);
        }
      },
    });
    probeField.classList.add('w-settings-sr-label');
    if (probeField.controlEl) {
      probeField.controlEl.dataset.inspectorEventProbe = '1';
      probeField.controlEl.setAttribute(
        'aria-label',
        'Match hooks against event kind',
      );
    }
    const presetRow = host.el('div', {class: 'w-insp-chips'});
    for (const preset of HOOK_PROBE_PRESETS) {
      const isActive = eventProbe.trim() === preset;
      const chip = createChip({
        label: preset,
        pressed: isActive,
        onClick: () => {
          eventProbe = isActive ? '' : preset;
          renderBody();
        },
      });
      chip.dataset.hookPreset = preset;
      presetRow.appendChild(chip);
    }
    const probeBar = createCard({
      elevation: 'low',
      className: 'w-insp-probe-bar',
      body: [probeField, presetRow],
    });
    body.appendChild(probeBar);

    const probe = eventProbe.trim();
    const list = (data?.hooks || []).filter((h: InspectHookEntry) => {
      if (
        probe &&
        (!h.enabled || !h.permitted || !matchesEventPattern(h.pattern, probe))
      ) {
        return false;
      }
      if (!q) return true;
      return `${h.pattern} ${h.plugin} ${h.mode} ${h.delivery} ${h.state}`
        .toLowerCase()
        .includes(q);
    });
    const listEl = createList<InspectHookEntry>({
      items: list,
      gap: 'sm',
      ariaLabel: 'Inspected hooks',
      getKey: (h, idx) => `${h.plugin}:${h.pattern}:${h.order}:${idx}`,
      renderItem: (h, idx) => {
        const stepLabel = probe ? `step ${idx + 1}` : `#${h.order}`;
        const modeState =
          h.mode === 'blocking' ? 'idle' : h.mode === 'observe' ? 'ok' : 'warn';
        const actions: HTMLElement[] = [
          createBadge(stepLabel, {variant: 'pill'}),
          createBadge(h.mode, {variant: 'state', state: modeState}),
        ];
        if (!h.enabled || !h.permitted) {
          actions.push(
            createBadge('inactive', {variant: 'state', state: 'warn'}),
          );
        }
        const card = createCard({
          elevation: 'low',
          className: 'w-insp-item w-insp-item-compact',
          title: h.pattern,
          subtitle: `← ${h.plugin} · prio ${h.priority} · ${h.timeout_ms}ms · state:${h.state}`,
          actions,
        });
        card.dataset.inspectHook = `${h.plugin}:${h.pattern}`;
        return card;
      },
      empty: {
        state: 'empty',
        title: 'No matching hooks',
        message: probe
          ? `No active hooks match event "${probe}".`
          : 'No hooks match the current filter.',
      },
    });
    if (list.length > 0) listEl.dataset.inspectorList = 'hooks';
    body.appendChild(listEl);
    return list.length;
  }

  function renderTools(body: HTMLElement, q: string): number {
    const list = (data?.tools || []).filter((t: InspectToolEntry) => {
      if (!q) return true;
      return `${t.name} ${t.source} ${t.source_kind} ${t.door} ${t.description}`
        .toLowerCase()
        .includes(q);
    });
    const listEl = createList<InspectToolEntry>({
      items: list,
      gap: 'sm',
      ariaLabel: 'Inspected tools',
      getKey: (t) => t.name,
      renderItem: (t) => {
        const key = `tools:${t.name}`;
        const isOpen = expandedItems.has(key) || list.length === 1;
        const actions: HTMLElement[] = [
          createBadge(t.door, {
            variant: 'state',
            state: doorBadgeState(t.door),
          }),
          createBadge(`${t.source} (${t.source_kind})`, {variant: 'pill'}),
        ];
        if (!t.enabled || !t.permitted) {
          actions.push(
            createBadge('blocked', {variant: 'state', state: 'bad'}),
          );
        }
        if (t.timeout_ms) {
          actions.push(createBadge(`${t.timeout_ms}ms`, {variant: 'pill'}));
        }
        actions.push(
          mkSettingsBtn(
            host,
            isOpen ? 'Hide schema' : 'Schema',
            {'data-action': 'inspector-toggle-schema'},
            () => {
              if (expandedItems.has(key)) expandedItems.delete(key);
              else expandedItems.add(key);
              renderBody();
            },
          ),
          mkSettingsBtn(
            host,
            'Dry-run',
            {'data-action': 'inspector-try-tool'},
            () => {
              facet = 'scratch';
              scratch.prefillTool(t.name, t.parameters);
              renderBody();
            },
          ),
        );
        const bodyNodes: HTMLElement[] = [];
        if (t.description) {
          bodyNodes.push(host.el('div', {class: 'w-insp-desc'}, t.description));
        }
        if (isOpen) {
          bodyNodes.push(
            host.el(
              'pre',
              {class: 'w-insp-pre', 'data-tool-schema': t.name},
              formatPrettyJson(t.parameters),
            ),
          );
        }
        const card = createCard({
          elevation: 'low',
          className: 'w-insp-item',
          title: t.name,
          actions,
          body: bodyNodes.length > 0 ? bodyNodes : undefined,
        });
        card.dataset.inspectTool = t.name;
        return card;
      },
      empty: {
        state: 'empty',
        title: 'No matching tools',
        message: 'No registered tools match the current filter.',
      },
    });
    if (list.length > 0) listEl.dataset.inspectorList = 'tools';
    body.appendChild(listEl);
    return list.length;
  }

  function renderMethods(body: HTMLElement, q: string): number {
    const list = (data?.methods || []).filter((m: InspectMethodEntry) => {
      if (!q) return true;
      return `${m.method} ${m.mode} ${m.category} ${m.providers.join(' ')}`
        .toLowerCase()
        .includes(q);
    });
    const listEl = createList<InspectMethodEntry>({
      items: list,
      gap: 'sm',
      ariaLabel: 'Inspected RPC methods',
      getKey: (m) => m.method,
      renderItem: (m) => {
        const key = `methods:${m.method}`;
        const isOpen = expandedItems.has(key) || list.length === 1;
        const modeState =
          m.mode === 'stream' ? 'warn' : m.mode === 'notify' ? 'ok' : 'idle';
        const actions: HTMLElement[] = [
          createBadge(m.mode, {variant: 'state', state: modeState}),
          createBadge(m.category, {variant: 'pill'}),
        ];
        if (m.live_verified) {
          actions.push(createBadge('live', {variant: 'state', state: 'ok'}));
        }
        actions.push(
          mkSettingsBtn(
            host,
            isOpen ? 'Hide schema' : 'Schema',
            {'data-action': 'inspector-toggle-method-schema'},
            () => {
              if (expandedItems.has(key)) expandedItems.delete(key);
              else expandedItems.add(key);
              renderBody();
            },
          ),
          mkSettingsBtn(
            host,
            'Dry-run',
            {'data-action': 'inspector-try-rpc'},
            () => {
              facet = 'scratch';
              scratch.prefillRpc(m.method, m.input_schema);
              renderBody();
            },
          ),
        );
        let schemaPre: HTMLElement | undefined;
        if (isOpen) {
          const schemas: Record<string, unknown> = {
            input_schema: m.input_schema,
          };
          if (m.output_schema) schemas.output_schema = m.output_schema;
          if (m.chunk_schema) schemas.chunk_schema = m.chunk_schema;
          schemaPre = host.el(
            'pre',
            {class: 'w-insp-pre', 'data-method-schema': m.method},
            formatPrettyJson(schemas),
          );
        }
        const card = createCard({
          elevation: 'low',
          className: 'w-insp-item',
          title: m.method,
          subtitle:
            m.providers.length > 0
              ? `providers: ${m.providers.join(', ')}`
              : undefined,
          actions,
          body: schemaPre,
        });
        card.dataset.inspectMethod = m.method;
        return card;
      },
      empty: {
        state: 'empty',
        title: 'No matching MethodSpecs',
        message: 'No registered RPC methods match the current filter.',
      },
    });
    if (list.length > 0) listEl.dataset.inspectorList = 'methods';
    body.appendChild(listEl);
    return list.length;
  }

  function renderConfig(body: HTMLElement, q: string): number {
    const cfg = data?.config;
    if (!cfg) return 0;

    const stack = host.el('div', {
      class: 'w-insp-layers',
      'data-inspector-config-layers': '1',
    });
    for (const layer of cfg.layers) {
      const chip = createCard({
        elevation: 'low',
        className: `w-insp-layer-card${layer.loaded ? ' is-loaded' : ''}`,
        subtitle: layer.path ? shortenHomePath(layer.path) : layer.label,
        actions: [
          createBadge(`#${layer.precedence} ${layer.id}`, {
            variant: 'state',
            state: layer.loaded ? 'ok' : 'idle',
          }),
          createBadge(`${layer.key_count} keys`, {variant: 'pill'}),
        ],
      });
      chip.dataset.configLayer = layer.id;
      stack.appendChild(chip);
    }
    body.appendChild(stack);

    const entries = cfg.entries.filter((e) => {
      if (overridesOnly && !e.is_override) return false;
      if (!q) return true;
      return `${e.key} ${e.source_id} ${e.source_kind} ${formatInlineValue(e.value)}`
        .toLowerCase()
        .includes(q);
    });
    const listEl = createList<(typeof entries)[number]>({
      items: entries,
      gap: 'sm',
      ariaLabel: 'Effective config keys',
      getKey: (e) => e.key,
      renderItem: (e) => {
        const srcState =
          e.source_kind === 'cli' || e.source_kind === 'env'
            ? 'warn'
            : e.is_override
              ? 'idle'
              : 'ok';
        const actions: HTMLElement[] = [
          host.el('code', {class: 'w-insp-val'}, formatInlineValue(e.value)),
          createBadge(`← ${e.source_id}`, {variant: 'state', state: srcState}),
        ];
        if (e.restart_required) {
          actions.push(createBadge('restart', {variant: 'pill'}));
        }
        if (e.redacted) {
          actions.push(
            createBadge('redacted', {variant: 'state', state: 'warn'}),
          );
        }
        const trail =
          e.overridden && e.overridden.length > 0
            ? `overrides ${e.overridden.map((o) => `${o.layer_id}: ${formatInlineValue(o.value, 44)}`).join(' · ')}`
            : undefined;
        const card = createCard({
          elevation: 'low',
          className: 'w-insp-item w-insp-item-compact',
          title: e.key,
          subtitle: trail,
          actions,
        });
        card.dataset.inspectConfigKey = e.key;
        return card;
      },
      empty: {
        state: 'empty',
        title: 'No matching config keys',
        message: overridesOnly
          ? 'No active overrides above default values.'
          : 'No effective config keys match the filter.',
      },
    });
    if (entries.length > 0) listEl.dataset.inspectorList = 'config';
    body.appendChild(listEl);
    return entries.length;
  }

  function renderTables(body: HTMLElement, q: string): number {
    const list = (data?.tables || []).filter((t) => {
      if (!q) return true;
      return `${t.name} ${t.owner || ''} ${t.readers.join(' ')} ${t.writers.join(' ')}`
        .toLowerCase()
        .includes(q);
    });
    const listEl = createList<(typeof list)[number]>({
      items: list,
      gap: 'sm',
      ariaLabel: 'Declared Store tables',
      getKey: (t) => t.name,
      renderItem: (t) => {
        const actions: HTMLElement[] = [
          createBadge(
            t.core_table ? 'core' : `owner: ${t.owner || 'unowned'}`,
            {
              variant: 'state',
              state: t.core_table || t.owner ? 'ok' : 'warn',
            },
          ),
        ];
        if (t.primary_key) {
          actions.push(createBadge(`pk: ${t.primary_key}`, {variant: 'pill'}));
        }
        if (t.versioned) {
          actions.push(createBadge('versioned', {variant: 'pill'}));
        }
        const kv = createDetailKV([
          ['Writers', t.writers.join(', ') || 'none'],
          ['Readers', t.readers.join(', ') || 'none'],
          ['Columns', String(t.columns.length)],
        ]);
        const card = createCard({
          elevation: 'low',
          className: 'w-insp-item',
          title: t.name,
          actions,
          body: kv,
        });
        card.dataset.inspectTable = t.name;
        return card;
      },
      empty: {
        state: 'empty',
        title: 'No Store tables declared',
        message: q
          ? 'No tables match the current filter.'
          : 'No plugin-owned or accessed Store tables declared.',
      },
    });
    if (list.length > 0) listEl.dataset.inspectorList = 'tables';
    body.appendChild(listEl);
    return list.length;
  }

  function renderTrace(body: HTMLElement, q: string): number {
    const hooks = data?.hooks || [];
    const list = liveStream.filter((it) => {
      if (!q) return true;
      return `${it.stream} ${it.kind} ${it.actor} ${it.target}`
        .toLowerCase()
        .includes(q);
    });
    const visible = list.slice(0, 120);
    const listEl = createList<UnifiedTraceItem>({
      items: visible,
      gap: 'sm',
      ariaLabel: 'Live runtime trace events',
      getKey: (it) => it.id,
      renderItem: (it) => {
        const key = `trace:${it.id}`;
        const isOpen = expandedItems.has(key);
        const matchedCount = hooks.filter(
          (h) =>
            h.enabled && h.permitted && matchesEventPattern(h.pattern, it.kind),
        ).length;
        const actions: HTMLElement[] = [
          createBadge(it.stream, {
            variant: 'state',
            state: it.stream === 'turn' ? 'idle' : 'ok',
          }),
          createBadge(`#${it.seq}`, {variant: 'pill'}),
        ];
        if (matchedCount > 0) {
          actions.push(
            mkSettingsBtn(
              host,
              `${matchedCount} hook${matchedCount === 1 ? '' : 's'}`,
              {'data-action': 'trace-jump-hooks'},
              () => {
                jumpTo('hooks', it.kind);
              },
            ),
          );
        }
        if (it.payload !== null && it.payload !== undefined) {
          actions.push(
            mkSettingsBtn(
              host,
              isOpen ? 'Hide' : 'Payload',
              {'data-action': 'trace-toggle-payload'},
              () => {
                if (expandedItems.has(key)) expandedItems.delete(key);
                else expandedItems.add(key);
                renderBody();
              },
            ),
          );
        }
        const card = createCard({
          elevation: 'low',
          className: 'w-insp-item w-insp-item-compact',
          title: it.kind,
          subtitle: `${it.actor} → ${it.target}`,
          actions,
          body: isOpen
            ? host.el(
                'pre',
                {class: 'w-insp-pre'},
                formatPrettyJson(it.payload),
              )
            : undefined,
        });
        card.dataset.inspectTrace = it.kind;
        return card;
      },
      empty: {
        state: 'empty',
        title: tracePaused
          ? 'Live trace paused (0 events)'
          : 'Listening for live turn & Store events',
        message:
          'Agent turns, tool calls, model steps, and Store commits stream here automatically over /api/events.',
      },
    });
    if (visible.length > 0) listEl.dataset.inspectorList = 'trace';
    body.appendChild(listEl);
    return list.length;
  }

  function renderBody(): void {
    if (!refs) return;
    refs.facetTabs.setActive(facet);
    const isScratch = facet === 'scratch';
    const showSkeleton = loading && !data && !isScratch;
    refs.skeleton.hidden = !showSkeleton;
    refs.bodyHost.hidden = showSkeleton || isScratch;
    refs.scratchHost.hidden = !isScratch;
    refs.filterBar.hidden = isScratch || showSkeleton;
    refs.overridesLabel.hidden = facet !== 'config';
    refs.overridesChk.checked = overridesOnly;
    refs.traceActions.hidden = facet !== 'trace';
    const pauseLbl =
      refs.pauseBtn.querySelector<HTMLElement>('.imp-btn-label') ||
      refs.pauseBtn;
    pauseLbl.textContent = tracePaused ? 'Resume' : 'Pause';
    if (refs.filterInput.value !== filterQuery) {
      refs.filterInput.value = filterQuery;
    }
    refs.filterClear.hidden = !filterQuery;

    if (data) {
      const s = data.summary;
      refs.versionBadge.textContent = `v${data.imp_version} · rpc v${data.rpc_version}`;
      refs.summaryRow.replaceChildren(
        createBadge(`${s.plugins_active}/${s.plugins_total} plugins`, {
          variant: 'pill',
        }),
        createBadge(`${s.hooks_active} hooks`, {variant: 'pill'}),
        createBadge(`${s.tools_active} tools`, {variant: 'pill'}),
        createBadge(`${s.methods_total} methods`, {variant: 'pill'}),
        createBadge(`${s.config_overrides} overrides`, {
          variant: s.config_overrides > 0 ? 'state' : 'pill',
          state: s.config_overrides > 0 ? 'idle' : undefined,
        }),
        createBadge(`seq #${data.head_seq ?? 0}`, {variant: 'pill'}),
      );
      if (s.warnings_count > 0) {
        refs.summaryRow.appendChild(
          createBadge(
            `${s.warnings_count} warning${s.warnings_count === 1 ? '' : 's'}`,
            {
              variant: 'state',
              state: 'warn',
            },
          ),
        );
      }
      refs.warningsHost.replaceChildren();
      refs.warningsHost.hidden = data.contract_warnings.length === 0;
      for (const w of data.contract_warnings) {
        refs.warningsHost.appendChild(createBanner({tone: 'warn', message: w}));
      }
    }

    if (isScratch) {
      scratch.mount(refs.scratchHost);
      return;
    }
    if (showSkeleton) return;

    refs.bodyHost.replaceChildren();
    if (errorMsg && !data) {
      refs.bodyHost.appendChild(
        createStateCard({
          state: 'error',
          title: 'Inspector unavailable',
          message: errorMsg,
          actionLabel: 'Retry',
          onAction: () => void refresh(true),
        }),
      );
      refs.filterCount.textContent = '';
      return;
    }
    if (!data) return;

    const q = filterQuery.trim().toLowerCase();
    let count = 0;
    if (facet === 'plugins') count = renderPlugins(refs.bodyHost, q);
    else if (facet === 'hooks') count = renderHooks(refs.bodyHost, q);
    else if (facet === 'tools') count = renderTools(refs.bodyHost, q);
    else if (facet === 'methods') count = renderMethods(refs.bodyHost, q);
    else if (facet === 'config') count = renderConfig(refs.bodyHost, q);
    else if (facet === 'tables') count = renderTables(refs.bodyHost, q);
    else if (facet === 'trace') count = renderTrace(refs.bodyHost, q);
    refs.filterCount.textContent = `${count} shown`;
  }

  return {
    patch(panel: HTMLElement): void {
      if (!refs) {
        const versionBadge = createBadge('rpc v1', {variant: 'pill'});
        const chordBadge = createBadge('C-h f/m/h/c/p/t/s', {
          variant: 'pill',
          title:
            'Press Ctrl+H then f (tools), m (methods), h (hooks), c (config), p (plugins), t (trace), s (*scratch*), i (inspector), or ?/b (>inspect palette)',
        });
        const refreshBtn = mkSettingsBtn(
          host,
          'Refresh',
          {'data-action': 'inspector-refresh'},
          () => {
            void refresh(true);
          },
        );

        const summaryRow = host.el('div', {
          class: 'w-insp-summary',
          'data-inspector-summary': '1',
        });
        const warningsHost = host.el('div', {
          class: 'w-insp-warnings',
          hidden: 'hidden',
        });

        const facetTabs = createTabs({
          items: INSPECTOR_FACETS.map((f) => ({id: f.id, label: f.label})),
          activeId: facet,
          ariaLabel: 'Runtime Inspector facet',
          onSelect: (id: string) => {
            facet = id as InspectorFacet;
            filterQuery = '';
            renderBody();
          },
        });
        facetTabs.classList.add('w-insp-facet-tabs');
        facetTabs
          .querySelectorAll<HTMLButtonElement>('[role="tab"][data-tab-id]')
          .forEach((btn) => {
            btn.setAttribute('data-inspector-facet', btn.dataset.tabId || '');
          });

        const filterField = createField({
          label: 'Filter runtime inspector entries',
          type: 'search',
          placeholder: 'Filter current facet…',
          onInput: (val) => {
            filterQuery = val;
            renderBody();
          },
        });
        filterField.classList.add(
          'w-settings-sr-label',
          'w-settings-search-field',
        );
        const filterInput = filterField.controlEl as HTMLInputElement;
        filterInput.dataset.inspectorFilter = '1';
        filterInput.setAttribute(
          'aria-label',
          'Filter runtime inspector entries',
        );
        const filterClear = mkSettingsBtn(
          host,
          'Clear',
          {'data-action': 'inspector-filter-clear', hidden: 'hidden'},
          () => {
            filterQuery = '';
            renderBody();
          },
        );

        const overridesLabel = createField({
          label: 'Overrides only',
          type: 'checkbox',
          checked: overridesOnly,
          onChange: () => {
            overridesOnly = overridesChk.checked;
            renderBody();
          },
        });
        overridesLabel.hidden = true;
        const overridesChk = overridesLabel.controlEl as HTMLInputElement;
        overridesChk.dataset.inspectorOverridesOnly = '1';

        const traceActions = host.el('div', {
          class: 'w-insp-chips',
          hidden: 'hidden',
        });
        const pauseBtn = mkSettingsBtn(
          host,
          'Pause',
          {'data-action': 'inspector-trace-pause'},
          () => {
            tracePaused = !tracePaused;
            renderBody();
          },
        );
        const clearTraceBtn = mkSettingsBtn(
          host,
          'Clear',
          {'data-action': 'inspector-trace-clear'},
          () => {
            liveStream = [];
            seenTraceIds.clear();
            renderBody();
          },
        );
        traceActions.append(pauseBtn, clearTraceBtn);

        const filterCount = createBadge('0 shown', {variant: 'pill'});
        filterCount.dataset.inspectorCount = '1';
        const filterBar = createToolbar(
          [filterField, filterClear, overridesLabel],
          [traceActions, filterCount],
          {ariaLabel: 'Filter inspector facet'},
        );
        filterBar.classList.add('w-settings-toolbar', 'w-insp-toolbar');

        const skeleton = createSkeleton({variant: 'list'});
        skeleton.hidden = true;
        const bodyHost = host.el('div', {
          class: 'w-insp-body',
          'data-inspector-body': '1',
        });
        const scratchHost = host.el('div', {
          class: 'w-insp-body',
          'data-inspector-scratch-host': '1',
          hidden: 'hidden',
        });

        const card = createCard({
          elevation: 'low',
          className: 'w-insp-card',
          title: 'Runtime Inspector',
          actions: [versionBadge, chordBadge, refreshBtn],
          body: [
            summaryRow,
            warningsHost,
            facetTabs,
            filterBar,
            skeleton,
            bodyHost,
            scratchHost,
          ],
        });
        card.dataset.runtimeInspector = '1';
        panel.appendChild(card);
        refs = {
          versionBadge,
          summaryRow,
          warningsHost,
          facetTabs,
          filterBar,
          filterInput,
          filterClear,
          filterCount,
          overridesLabel,
          overridesChk,
          traceActions,
          pauseBtn,
          skeleton,
          bodyHost,
          scratchHost,
        };
      }
      if (!data && !loading) {
        void refresh(false);
      } else {
        traceDirtyWhileHidden = false;
        renderBody();
      }
    },
    refresh,
    navigate(nextFacet: InspectorFacet, query = ''): void {
      jumpTo(nextFacet, query);
      if (!data && !loading) void refresh(false);
    },
    pushStoreEvent(ev: InspectStoreEvent): void {
      if (tracePaused || !ev || typeof ev.kind !== 'string') return;
      const seq = Number(ev.seq || 0);
      const added = ingestTraceItem(
        {
          id:
            seq > 0
              ? `store:${seq}`
              : `store:live:${Date.now()}:${Math.random()}`,
          stream: 'store',
          seq,
          tsMs: Number(ev.created_at || Date.now()),
          kind: ev.kind,
          actor: ev.actor || 'store',
          target: ev.target || '-',
          payload: ev.payload ?? null,
        },
        true,
      );
      if (added) {
        if (data && seq > (data.head_seq || 0)) data.head_seq = seq;
        if (refs && facet === 'trace') {
          if (refs.facetTabs.isConnected) {
            traceDirtyWhileHidden = false;
            renderBody();
          } else {
            traceDirtyWhileHidden = true;
          }
        }
      }
    },
    pushTraceEntry(tr: InspectTraceEntry): void {
      if (tracePaused || !tr || typeof tr.kind !== 'string') return;
      const seq = Number(tr.seq || 0);
      const tsMs = Number(tr.ts_ms || Date.now());
      const added = ingestTraceItem(
        {
          id: `turn:${seq}:${tr.agent_id || ''}:${tr.kind}:${tsMs}`,
          stream: 'turn',
          seq,
          tsMs,
          kind: tr.kind,
          actor: tr.agent_id || tr.session || 'agent',
          target: tr.turn !== undefined ? `turn ${tr.turn}` : tr.session || '-',
          payload: tr.payload ?? null,
        },
        true,
      );
      if (added && refs && facet === 'trace') {
        if (refs.facetTabs.isConnected) {
          traceDirtyWhileHidden = false;
          renderBody();
        } else {
          traceDirtyWhileHidden = true;
        }
      }
    },
    flushDeferredTrace(): void {
      if (traceDirtyWhileHidden && refs && facet === 'trace' && refs.facetTabs.isConnected) {
        traceDirtyWhileHidden = false;
        renderBody();
      }
    },
    invalidate(): void {
      fetchedAt = 0;
    },
  };
}
